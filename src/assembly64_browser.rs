//! Iced UI for the Assembly64 browser tab.
//!
//! Replaces the old CSDB browser. The tab is structured as:
//! - **Search bar** (top): plain text + Type / Source / Rating / Recency /
//!   Sort dropdowns. The composed AQL is hidden by default; flip the
//!   "Advanced query" toggle to see and edit it.
//! - **Results list**: paged search hits, infinite-scroll style ("Load more").
//! - **Entry detail view**: file list + screenshot panel + Run/Mount/Download.
//! - **ZIP contents view**: same shape as the entry view but for files
//!   extracted from a downloaded ZIP.
//! - **Favorites view**: starred entries persisted to `assembly64.json`.
//!
//! Persistence (favorites + saved searches) lives in a small per-tab JSON
//! file alongside `settings.json` — no changes to the global settings module.

use crate::remote_device::RemoteDevice;
use iced::{
    widget::{
        button, checkbox, column, container, pick_list, row, rule, scrollable, text, text_input,
        tooltip, Column, Space,
    },
    Element, Length, Task,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use crate::archive::{extract_zip_to_dir, runnable_extracted_files, ExtractedFile, ExtractedZip};
use crate::assembly64::{
    rating_stars, AsmEntry, AsmFile, Assembly64Client, AssemblyError, BasicAuth, CategoryRegistry,
    Choice, CompoType, Presets, RatingFilter, RecencyFilter, SearchForm, Server, SortOrder,
    AUTH_REQUIRED, DEFAULT_PAGE_SIZE, DEFAULT_SERVER_URL,
};
use std::collections::HashMap;

/// Snapshot of the selected server + credentials, cloned into each
/// background task so requests made after a server switch can't mix targets.
#[derive(Clone)]
struct ClientCfg {
    user_agent: String,
    api_base: String,
    auth: Option<BasicAuth>,
}

impl ClientCfg {
    fn build(&self) -> Result<Assembly64Client, String> {
        Ok(Assembly64Client::with_defaults(&self.user_agent)
            .map_err(|e| e.to_string())?
            .with_server(self.api_base.clone(), self.auth.clone()))
    }
}

/// Login popup state for a basic-auth protected home server.
#[derive(Debug, Clone, Default)]
struct AuthDialog {
    username: String,
    password: String,
    remember: bool,
    /// Credentials were already sent and the server still said 401.
    failed: bool,
}

/// Credentials the user chose to remember, keyed by server URL.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SavedCredential {
    url: String,
    username: String,
    password: String,
}

/// Live compo-type id → label map. Falls back to a numeric placeholder
/// (`compo 28`) when an id isn't in the table — keeps the UI unbroken.
#[derive(Debug, Clone, Default)]
pub struct CompoTypeRegistry {
    map: std::collections::HashMap<u16, String>,
}

impl CompoTypeRegistry {
    pub fn new(types: Vec<CompoType>) -> Self {
        Self {
            map: types.into_iter().map(|c| (c.id, c.name)).collect(),
        }
    }

    pub fn label(&self, id: u16) -> String {
        self.map
            .get(&id)
            .cloned()
            .unwrap_or_else(|| format!("compo {}", id))
    }

    pub fn entries(&self) -> impl Iterator<Item = (u16, &str)> {
        self.map.iter().map(|(k, v)| (*k, v.as_str()))
    }
}

const HTTP_TIMEOUT_SECS: u64 = 30;
const DOWNLOAD_TIMEOUT_SECS: u64 = 120;
const NAME_DISPLAY_CAP: usize = 45;
const GROUP_DISPLAY_CAP: usize = 24;
const USER_AGENT_FALLBACK: &str = "ultimate64-manager";

// -----------------------------------------------------------------------------
// Sub-types reused inside the browser
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriveOption {
    A,
    B,
}

impl DriveOption {
    pub fn to_drive_string(&self) -> String {
        match self {
            DriveOption::A => "a".to_string(),
            DriveOption::B => "b".to_string(),
        }
    }

    pub fn device_number(&self) -> &'static str {
        match self {
            DriveOption::A => "8",
            DriveOption::B => "9",
        }
    }

    pub fn all() -> Vec<DriveOption> {
        vec![DriveOption::A, DriveOption::B]
    }
}

impl std::fmt::Display for DriveOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DriveOption::A => write!(f, "Drive A (8)"),
            DriveOption::B => write!(f, "Drive B (9)"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountMode {
    ReadOnly,
    ReadWrite,
}

impl std::fmt::Display for MountMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MountMode::ReadOnly => write!(f, "RO"),
            MountMode::ReadWrite => write!(f, "RW"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFilter {
    All,
    Runnable,
    Disk,
    Program,
    Music,
    Archive,
}

impl std::fmt::Display for FileFilter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            FileFilter::All => "All Files",
            FileFilter::Runnable => "Runnable",
            FileFilter::Disk => "Disk Images",
            FileFilter::Program => "Programs",
            FileFilter::Music => "Music (SID)",
            FileFilter::Archive => "Archives",
        };
        f.write_str(s)
    }
}

impl FileFilter {
    fn all() -> Vec<FileFilter> {
        vec![
            FileFilter::All,
            FileFilter::Runnable,
            FileFilter::Disk,
            FileFilter::Program,
            FileFilter::Music,
            FileFilter::Archive,
        ]
    }

    fn matches(&self, ext: &str) -> bool {
        match self {
            FileFilter::All => true,
            FileFilter::Runnable => {
                crate::file_types::is_runnable(ext) || crate::file_types::is_zip_file(ext)
            }
            FileFilter::Disk => crate::file_types::is_disk_image(ext),
            FileFilter::Program => matches!(ext, "prg" | "crt"),
            FileFilter::Music => ext == "sid",
            FileFilter::Archive => crate::file_types::is_zip_file(ext),
        }
    }
}

/// Action waiting on the drive-enable confirmation dialog.
#[derive(Debug, Clone)]
pub enum AsmPendingAction {
    RunFile(u64),
    MountFile(u64, MountMode),
    RunExtractedFile(usize),
    MountExtractedFile(usize, MountMode),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ViewState {
    Results,
    EntryDetails,
    ZipContents,
    Favorites,
}

// -----------------------------------------------------------------------------
// Persistence: favorites + saved searches
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Favorite {
    pub item_id: String,
    pub category_id: u16,
    pub name: String,
    pub group: Option<String>,
    /// Server URL the entry lives on. `None` = Assembly64 (also what
    /// favorites saved before home-server support deserialize to).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedSearch {
    pub name: String,
    /// Composed AQL string captured at save time.
    pub aql: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedState {
    #[serde(default)]
    favorites: Vec<Favorite>,
    #[serde(default)]
    saved_searches: Vec<SavedSearch>,
    /// Last selected server; `None` = Assembly64.
    #[serde(default)]
    selected_server: Option<Server>,
    /// Last fetched public home-server list, so the dropdown works offline.
    #[serde(default)]
    known_servers: Vec<Server>,
    /// Basic-auth logins the user ticked "Remember" for.
    #[serde(default)]
    credentials: Vec<SavedCredential>,
}

fn config_dir() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("ultimate64-manager"))
}

fn persistence_path() -> Option<PathBuf> {
    Some(config_dir()?.join("assembly64.json"))
}

fn presets_cache_path(server: &Server) -> Option<PathBuf> {
    Some(config_dir()?.join(format!("assembly64_presets{}.json", cache_suffix(server))))
}

fn categories_cache_path(server: &Server) -> Option<PathBuf> {
    Some(config_dir()?.join(format!(
        "assembly64_categories{}.json",
        cache_suffix(server)
    )))
}

fn compo_types_cache_path(server: &Server) -> Option<PathBuf> {
    Some(config_dir()?.join(format!(
        "assembly64_compotypes{}.json",
        cache_suffix(server)
    )))
}

/// Cache-file suffix: empty for Assembly64 (keeps the original filenames),
/// a filesystem-safe slug of the URL for home servers.
fn cache_suffix(server: &Server) -> String {
    if server.is_assembly64() {
        return String::new();
    }
    let host = server
        .url
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let slug: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("_{}", slug)
}

/// Dropdown contents before the server's own presets arrive. The hardcoded
/// source/type keys only exist on Assembly64; home servers start with just
/// the "Any" rows.
fn baseline_presets(server: &Server) -> Presets {
    if server.is_assembly64() {
        Presets::baseline()
    } else {
        Presets {
            sources: vec![Choice::any("Any source")],
            types: vec![Choice::any("Any type")],
            subcats: Vec::new(),
        }
    }
}

fn load_persisted() -> PersistedState {
    let path = match persistence_path() {
        Some(p) => p,
        None => return PersistedState::default(),
    };
    if !path.exists() {
        return PersistedState::default();
    }
    match std::fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => PersistedState::default(),
    }
}

fn save_persisted(state: &PersistedState) {
    let Some(path) = persistence_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string_pretty(state) {
        let _ = std::fs::write(&path, s);
    }
}

fn load_cached_presets(server: &Server) -> Option<Presets> {
    let path = presets_cache_path(server)?;
    let s = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&s).ok()
}

fn save_cached_presets(server: &Server, presets: &Presets) {
    let Some(path) = presets_cache_path(server) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string_pretty(presets) {
        let _ = std::fs::write(&path, s);
    }
}

/// Cache file shape for the category registry — store the raw entry list and
/// rebuild the HashMap at load time.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CategoryCache {
    entries: Vec<crate::assembly64::CategoryInfo>,
}

fn load_cached_categories(server: &Server) -> Option<CategoryRegistry> {
    let path = categories_cache_path(server)?;
    let s = std::fs::read_to_string(&path).ok()?;
    let cache: CategoryCache = serde_json::from_str(&s).ok()?;
    Some(CategoryRegistry::new(cache.entries))
}

fn save_cached_categories(server: &Server, registry: &CategoryRegistry) {
    let Some(path) = categories_cache_path(server) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let cache = CategoryCache {
        entries: registry.entries().cloned().collect(),
    };
    if let Ok(s) = serde_json::to_string_pretty(&cache) {
        let _ = std::fs::write(&path, s);
    }
}

fn load_cached_compo_types(server: &Server) -> Option<Vec<CompoType>> {
    let path = compo_types_cache_path(server)?;
    let s = std::fs::read_to_string(&path).ok()?;
    serde_json::from_str(&s).ok()
}

fn save_cached_compo_types(server: &Server, types: &[CompoType]) {
    let Some(path) = compo_types_cache_path(server) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(s) = serde_json::to_string_pretty(types) {
        let _ = std::fs::write(&path, s);
    }
}

// -----------------------------------------------------------------------------
// Messages
// -----------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Assembly64BrowserMessage {
    // Server-driven preset / category / compo-type metadata refresh.
    RefreshPresets,
    /// Each carries the server URL the request was made against, so a
    /// response that lands after a server switch is dropped.
    PresetsLoaded(String, Result<Presets, String>),
    CategoriesLoaded(String, Result<CategoryRegistry, String>),
    CompoTypesLoaded(String, Result<Vec<CompoType>, String>),

    // Home servers
    ServersLoaded(Result<Vec<Server>, String>),
    ServerSelected(Server),
    AuthUsernameChanged(String),
    AuthPasswordChanged(String),
    AuthRememberToggled(bool),
    AuthSubmit,
    AuthCancel,

    // Per-entry metadata for the detail view (handle / event / place / compo).
    /// Returned for the (item_id, category_id) embedded in the request —
    /// dropped if the user navigated away before it arrived.
    EntryMetadataLoaded(Result<AsmEntry, String>),

    // Search form
    FreeTextChanged(String),
    TypeFilterChanged(Choice),
    SourceFilterChanged(Choice),
    RatingFilterChanged(RatingFilter),
    RecencyFilterChanged(RecencyFilter),
    SortChanged(SortOrder),
    SearchSubmit,
    /// Clear all form filters and re-run as a "show latest entries" query.
    ResetAndShowLatest,
    LoadMore,
    SearchCompleted(String, Result<SearchResultsBatch, String>),

    // Advanced query disclosure
    ToggleAdvancedQuery(bool),

    // Saved searches
    NewSavedSearchNameChanged(String),
    SaveCurrentSearch,
    ApplySavedSearch(String),  // by name
    RemoveSavedSearch(String), // by name

    // Favorites
    ShowFavorites,
    ToggleFavorite(String, u16, String, Option<String>),
    OpenFavorite(String, u16, String),

    // External link
    OpenInBrowser(String),

    // Entry selection
    SelectEntry(String, u16), // item_id, category_id
    EntryFilesLoaded(Result<EntryFilesBatch, String>),
    BackToList,

    // Screenshot
    ScreenshotLoaded(Result<Option<Vec<u8>>, String>),

    // Files
    SelectFile(u64),
    DownloadFile(u64),
    DownloadCompleted(Result<PathBuf, String>),
    /// Download every file in the selected entry into its category folder.
    DownloadAll,
    DownloadAllCompleted(Result<usize, String>),
    /// Request cancellation of the in-flight batch download.
    CancelDownloadAll,
    RunFile(u64),
    DoRunFile(u64),
    RunFileCompleted(Result<String, String>),
    MountFile(u64, MountMode),
    DoMountFile(u64, MountMode),
    MountCompleted(Result<String, String>),
    /// Download a SID and open it in the Music Player tab (subsongs + song
    /// lengths) instead of firing a bare `sid_play`.
    PlayInMusicPlayer(u64),
    /// Same for a file already extracted from a downloaded ZIP.
    PlayExtractedInMusicPlayer(usize),
    /// Download-to-disk finished; carries the saved path to hand off.
    MusicPlayerHandoffReady(Result<PathBuf, String>),
    /// Signal intercepted by `main` to switch to the Music Player tab and play
    /// `path`. The browser itself does nothing with it.
    OpenSidInMusicPlayer(PathBuf),

    /// Download a file and copy it onto the device's storage via FTP, into an
    /// `Assembly64/<Category>/` folder mirroring the local download layout.
    SendToDevice(u64),
    /// Same for a file already extracted from a downloaded ZIP.
    SendExtractedToDevice(usize),
    /// Download-to-disk finished; carries `(saved path, remote subdir)`.
    SendToDeviceReady(Result<(PathBuf, String), String>),
    /// Signal intercepted by `main` to FTP-upload `path` into
    /// `<Remote pane cwd>/<subdir>`, creating the folder chain. The browser
    /// itself does nothing with it.
    UploadToDevice(PathBuf, String),

    // Drive enable dialog
    CheckDriveBeforeAction(AsmPendingAction),
    DriveCheckComplete(Result<bool, String>, AsmPendingAction),
    ConfirmEnableDrive,
    CancelEnableDrive,
    EnableDriveComplete(Result<(), String>),

    // Drive selection / file filter
    DriveSelected(DriveOption),
    FilterChanged(FileFilter),

    // ZIP
    ExtractZip(u64),
    ZipExtracted(Result<ExtractedZip, String>),
    SelectExtractedFile(usize),
    RunExtractedFile(usize),
    DoRunExtractedFile(usize),
    RunExtractedFileCompleted(Result<String, String>),
    MountExtractedFile(usize, MountMode),
    DoMountExtractedFile(usize, MountMode),
    MountExtractedFileCompleted(Result<String, String>),
    CloseZipView,
}

/// One page of search results plus the offset they correspond to (so we can
/// decide whether to append vs. replace, and where to start the next page).
#[derive(Debug, Clone)]
pub struct SearchResultsBatch {
    pub query: String,
    pub offset: u32,
    pub entries: Vec<AsmEntry>,
}

#[derive(Debug, Clone)]
pub struct EntryFilesBatch {
    pub item_id: String,
    pub category_id: u16,
    pub files: Vec<AsmFile>,
}

// -----------------------------------------------------------------------------
// State
// -----------------------------------------------------------------------------

pub struct Assembly64Browser {
    view_state: ViewState,

    // Search form + results
    search_form: SearchForm,
    last_query: String,
    next_offset: u32,
    has_more: bool,
    results: Vec<AsmEntry>,
    show_advanced_query: bool,

    // Saved searches + favorites
    favorites: Vec<Favorite>,
    saved_searches: Vec<SavedSearch>,
    new_saved_search_name: String,

    // Selected entry / files
    selected_entry: Option<AsmEntry>,
    entry_files: Vec<AsmFile>,
    selected_file_id: Option<u64>,

    // ZIP
    extracted_zip: Option<ExtractedZip>,
    selected_extracted_file_index: Option<usize>,

    // Drive
    selected_drive: DriveOption,
    drive_enable_dialog: Option<(DriveOption, AsmPendingAction)>,

    file_filter: FileFilter,

    // Server-driven dropdown contents and id→label maps. Populated from
    // disk cache on startup, refreshed from the API on first tab open.
    presets: Presets,
    category_registry: CategoryRegistry,
    compo_type_registry: CompoTypeRegistry,
    presets_loaded_from_server: bool,

    // Home servers: Assembly64 first, then the public list.
    servers: Vec<Server>,
    current_server: Server,
    servers_requested: bool,
    /// Basic-auth credentials in use this session, keyed by server URL.
    credentials: HashMap<String, BasicAuth>,
    /// Subset the user asked to remember (persisted).
    saved_credentials: Vec<SavedCredential>,
    auth_dialog: Option<AuthDialog>,

    // Status
    status_message: Option<String>,
    is_loading: bool,
    /// Set to request cancellation of the in-flight batch download; checked
    /// between files so a long "Download all" can be stopped.
    cancel_flag: Arc<std::sync::atomic::AtomicBool>,

    // Screenshot
    screenshot_handle: Option<iced::widget::image::Handle>,
    screenshot_loading: bool,

    // Disk
    download_dir: PathBuf,

    user_agent: String,
}

impl Default for Assembly64Browser {
    fn default() -> Self {
        Self::new()
    }
}

impl Assembly64Browser {
    pub fn new() -> Self {
        let download_dir = dirs::config_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")))
            .join("ultimate64-manager")
            .join("Assembly64");

        let persisted = load_persisted();
        let current_server = persisted
            .selected_server
            .clone()
            .unwrap_or_else(Server::assembly64);
        let mut servers = vec![Server::assembly64()];
        servers.extend(persisted.known_servers.iter().cloned());
        if !servers.contains(&current_server) {
            servers.push(current_server.clone());
        }
        let credentials: HashMap<String, BasicAuth> = persisted
            .credentials
            .iter()
            .map(|c| {
                (
                    c.url.clone(),
                    BasicAuth {
                        username: c.username.clone(),
                        password: c.password.clone(),
                    },
                )
            })
            .collect();

        // Prefer the on-disk cache; fall back to the hardcoded baseline so
        // the dropdowns are usable on the very first run.
        let presets = load_cached_presets(&current_server)
            .unwrap_or_else(|| baseline_presets(&current_server));
        let category_registry = load_cached_categories(&current_server)
            .unwrap_or_default()
            .with_builtin_fallback(current_server.is_assembly64());
        let compo_type_registry =
            CompoTypeRegistry::new(load_cached_compo_types(&current_server).unwrap_or_default());

        let user_agent = format!("{}/{}", USER_AGENT_FALLBACK, env!("CARGO_PKG_VERSION"));

        Self {
            view_state: ViewState::Results,
            search_form: SearchForm::default(),
            last_query: String::new(),
            next_offset: 0,
            has_more: false,
            results: Vec::new(),
            show_advanced_query: false,
            favorites: persisted.favorites,
            saved_searches: persisted.saved_searches,
            new_saved_search_name: String::new(),
            selected_entry: None,
            entry_files: Vec::new(),
            selected_file_id: None,
            extracted_zip: None,
            selected_extracted_file_index: None,
            selected_drive: DriveOption::A,
            drive_enable_dialog: None,
            file_filter: FileFilter::Runnable,
            presets,
            category_registry,
            compo_type_registry,
            presets_loaded_from_server: false,
            servers,
            current_server,
            servers_requested: false,
            credentials,
            saved_credentials: persisted.credentials,
            auth_dialog: None,
            status_message: None,
            is_loading: false,
            cancel_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            screenshot_handle: None,
            screenshot_loading: false,
            download_dir,
            user_agent,
        }
    }

    pub fn has_content(&self) -> bool {
        !self.results.is_empty()
    }

    pub fn is_busy(&self) -> bool {
        self.is_loading
    }

    fn persist(&self) {
        let state = PersistedState {
            favorites: self.favorites.clone(),
            saved_searches: self.saved_searches.clone(),
            selected_server: if self.on_assembly64() {
                None
            } else {
                Some(self.current_server.clone())
            },
            known_servers: self
                .servers
                .iter()
                .filter(|s| !s.is_assembly64())
                .cloned()
                .collect(),
            credentials: self.saved_credentials.clone(),
        };
        save_persisted(&state);
    }

    /// Everything a background task needs to talk to the selected server.
    fn client_cfg(&self) -> ClientCfg {
        ClientCfg {
            user_agent: self.user_agent.clone(),
            api_base: self.current_server.api_base(),
            auth: self.credentials.get(&self.current_server.url).cloned(),
        }
    }

    fn on_assembly64(&self) -> bool {
        self.current_server.is_assembly64()
    }

    /// csdb.dk link — only meaningful on Assembly64, where category ids are
    /// the CSDB-bound ones. Home servers reuse the same numbers for anything.
    fn csdb_url(&self, entry: &AsmEntry) -> Option<String> {
        if self.on_assembly64() {
            entry.csdb_release_url()
        } else {
            None
        }
    }

    fn source_color(&self, category_id: u16) -> iced::Color {
        if self.on_assembly64() {
            source_color(category_id)
        } else {
            iced::Color::from_rgb(0.7, 0.7, 0.75)
        }
    }

    fn is_current_server_favorite(&self, f: &Favorite) -> bool {
        f.server.as_deref().unwrap_or(DEFAULT_SERVER_URL) == self.current_server.url
    }

    fn set_category_registry(&mut self, registry: CategoryRegistry) {
        self.category_registry = registry.with_builtin_fallback(self.on_assembly64());
    }

    /// Category folder name, nested under the server name for home servers
    /// so "Games" from two servers don't land in the same folder.
    fn category_path_parts(&self, category_id: u16) -> Vec<String> {
        let cat = sanitize_dirname(&self.category_registry.label(category_id));
        if self.on_assembly64() {
            vec![cat]
        } else {
            vec![sanitize_dirname(&self.current_server.name), cat]
        }
    }

    fn local_category_dir(&self, category_id: u16) -> PathBuf {
        let mut p = self.download_dir.clone();
        for part in self.category_path_parts(category_id) {
            p.push(part);
        }
        p
    }

    fn device_subdir(&self, category_id: u16) -> String {
        let mut parts = vec!["Assembly64".to_string()];
        parts.extend(self.category_path_parts(category_id));
        parts.join("/")
    }

    /// Open the login popup when a request came back 401. Returns true when
    /// the error was an auth failure (caller should not show it as a plain
    /// error).
    fn handle_auth_error(&mut self, err: &str) -> bool {
        if err != AUTH_REQUIRED {
            return false;
        }
        if self.auth_dialog.is_none() {
            let existing = self.credentials.get(&self.current_server.url);
            self.auth_dialog = Some(AuthDialog {
                username: existing.map(|a| a.username.clone()).unwrap_or_default(),
                password: String::new(),
                remember: self
                    .saved_credentials
                    .iter()
                    .any(|c| c.url == self.current_server.url),
                failed: existing.is_some(),
            });
        }
        self.status_message = Some(format!("{} requires a login", self.current_server.name));
        true
    }

    /// Reload presets/categories and re-run the current search — used after
    /// switching servers or logging in.
    fn reload_server(&mut self) -> Task<Assembly64BrowserMessage> {
        self.presets_loaded_from_server = false;
        Task::batch([
            Task::done(Assembly64BrowserMessage::RefreshPresets),
            Task::done(Assembly64BrowserMessage::SearchSubmit),
        ])
    }

    // -------------------------------------------------------------------------
    // update
    // -------------------------------------------------------------------------

    pub fn update_impl(
        &mut self,
        message: Assembly64BrowserMessage,
        connection: Option<Arc<Mutex<dyn RemoteDevice>>>,
        host: Option<String>,
        password: Option<String>,
    ) -> Task<Assembly64BrowserMessage> {
        use Assembly64BrowserMessage as M;

        match message {
            // ── server-driven preset / category metadata ────────────────
            M::RefreshPresets => {
                let servers_task = if self.servers_requested {
                    Task::none()
                } else {
                    self.servers_requested = true;
                    let user_agent = self.user_agent.clone();
                    Task::perform(
                        async move {
                            let http = crate::net_utils::build_external_client(
                                &user_agent,
                                HTTP_TIMEOUT_SECS,
                            )
                            .map_err(|e| e.to_string())?;
                            crate::assembly64::fetch_public_servers(&http)
                                .await
                                .map_err(|e| e.to_string())
                        },
                        M::ServersLoaded,
                    )
                };
                if self.presets_loaded_from_server {
                    return servers_task;
                }
                let url = self.current_server.url.clone();
                let cfg = self.client_cfg();
                let presets_task = Task::perform(
                    async move {
                        let client = cfg.build()?;
                        client.presets().await.map_err(|e| e.to_string())
                    },
                    {
                        let url = url.clone();
                        move |r| M::PresetsLoaded(url.clone(), r)
                    },
                );
                let cfg = self.client_cfg();
                let categories_task = Task::perform(
                    async move {
                        let client = cfg.build()?;
                        client.category_registry().await.map_err(|e| e.to_string())
                    },
                    {
                        let url = url.clone();
                        move |r| M::CategoriesLoaded(url.clone(), r)
                    },
                );
                let cfg = self.client_cfg();
                let compo_types_task = Task::perform(
                    async move {
                        let client = cfg.build()?;
                        client.compo_types().await.map_err(|e| e.to_string())
                    },
                    move |r| M::CompoTypesLoaded(url.clone(), r),
                );
                Task::batch([
                    servers_task,
                    presets_task,
                    categories_task,
                    compo_types_task,
                ])
            }
            M::ServersLoaded(result) => {
                match result {
                    Ok(list) => {
                        let mut servers = vec![Server::assembly64()];
                        servers.extend(list);
                        // Keep the selected server reachable even if its
                        // owner has since made it private.
                        if !servers.contains(&self.current_server) {
                            servers.push(self.current_server.clone());
                        }
                        self.servers = servers;
                        self.persist();
                    }
                    Err(e) => {
                        self.servers_requested = false;
                        log::warn!("Home server list refresh failed: {}", e);
                    }
                }
                Task::none()
            }
            M::ServerSelected(server) => {
                if server == self.current_server {
                    return Task::none();
                }
                self.current_server = server;
                self.auth_dialog = None;
                // Server-specific state: ids and category keys differ.
                self.presets = load_cached_presets(&self.current_server)
                    .unwrap_or_else(|| baseline_presets(&self.current_server));
                let registry = load_cached_categories(&self.current_server).unwrap_or_default();
                self.set_category_registry(registry);
                self.compo_type_registry = CompoTypeRegistry::new(
                    load_cached_compo_types(&self.current_server).unwrap_or_default(),
                );
                self.search_form.type_filter = Choice::any("Any type");
                self.search_form.source_filter = Choice::any("Any source");
                self.results.clear();
                self.selected_entry = None;
                self.entry_files.clear();
                self.selected_file_id = None;
                self.extracted_zip = None;
                self.selected_extracted_file_index = None;
                self.screenshot_handle = None;
                self.screenshot_loading = false;
                self.view_state = ViewState::Results;
                self.persist();
                self.reload_server()
            }
            M::AuthUsernameChanged(v) => {
                if let Some(d) = &mut self.auth_dialog {
                    d.username = v;
                }
                Task::none()
            }
            M::AuthPasswordChanged(v) => {
                if let Some(d) = &mut self.auth_dialog {
                    d.password = v;
                }
                Task::none()
            }
            M::AuthRememberToggled(v) => {
                if let Some(d) = &mut self.auth_dialog {
                    d.remember = v;
                }
                Task::none()
            }
            M::AuthSubmit => {
                let Some(dialog) = self.auth_dialog.take() else {
                    return Task::none();
                };
                if dialog.username.trim().is_empty() {
                    self.auth_dialog = Some(dialog);
                    return Task::none();
                }
                let url = self.current_server.url.clone();
                let auth = BasicAuth {
                    username: dialog.username.trim().to_string(),
                    password: dialog.password,
                };
                self.saved_credentials.retain(|c| c.url != url);
                if dialog.remember {
                    self.saved_credentials.push(SavedCredential {
                        url: url.clone(),
                        username: auth.username.clone(),
                        password: auth.password.clone(),
                    });
                }
                self.credentials.insert(url, auth);
                self.persist();
                self.status_message = Some("Logging in…".into());
                self.reload_server()
            }
            M::AuthCancel => {
                self.auth_dialog = None;
                self.is_loading = false;
                self.status_message = Some(format!(
                    "{} requires a login — pick another server or search again to log in",
                    self.current_server.name
                ));
                Task::none()
            }
            M::PresetsLoaded(url, result) => {
                if url != self.current_server.url {
                    return Task::none();
                }
                match result {
                    Ok(presets) => {
                        // Migrate the user's currently selected source/type
                        // by aql_key so a refresh doesn't clobber a chosen
                        // filter (server might rename labels).
                        if !self.search_form.source_filter.is_any() {
                            if let Some(c) = presets
                                .sources
                                .iter()
                                .find(|c| c.aql_key == self.search_form.source_filter.aql_key)
                            {
                                self.search_form.source_filter = c.clone();
                            }
                        }
                        if !self.search_form.type_filter.is_any() {
                            if let Some(c) = presets
                                .types
                                .iter()
                                .find(|c| c.aql_key == self.search_form.type_filter.aql_key)
                            {
                                self.search_form.type_filter = c.clone();
                            }
                        }
                        save_cached_presets(&self.current_server, &presets);
                        self.presets = presets;
                        self.presets_loaded_from_server = true;
                    }
                    Err(e) => {
                        self.handle_auth_error(&e);
                        // Failure is non-fatal — we keep the cached / baseline
                        // dropdowns and let the user retry next session.
                        log::warn!("Assembly64 presets refresh failed: {}", e);
                    }
                }
                Task::none()
            }
            M::CategoriesLoaded(url, result) => {
                if url != self.current_server.url {
                    return Task::none();
                }
                match result {
                    Ok(registry) => {
                        save_cached_categories(&self.current_server, &registry);
                        self.set_category_registry(registry);
                    }
                    Err(e) => {
                        log::warn!("Assembly64 categories refresh failed: {}", e);
                    }
                }
                Task::none()
            }
            M::CompoTypesLoaded(url, result) => {
                if url != self.current_server.url {
                    return Task::none();
                }
                match result {
                    Ok(types) => {
                        save_cached_compo_types(&self.current_server, &types);
                        self.compo_type_registry = CompoTypeRegistry::new(types);
                    }
                    Err(e) => {
                        log::warn!("Assembly64 compo types refresh failed: {}", e);
                    }
                }
                Task::none()
            }
            M::EntryMetadataLoaded(result) => {
                if let Ok(meta) = result {
                    // Drop stale responses if the user navigated away.
                    if let Some(current) = &self.selected_entry {
                        if current.item_id == meta.item_id
                            && current.category_id == meta.category_id
                        {
                            // Merge: server fields fill in any gaps left by
                            // the search-result stub. Where both sides have
                            // a value, the server (meta) wins.
                            self.selected_entry = Some(merge_entry(current.clone(), meta));
                        }
                    }
                }
                // Errors are non-fatal — detail view still has the search-
                // result fields. Just log.
                Task::none()
            }

            // ── search form fields ──────────────────────────────────────
            M::FreeTextChanged(v) => {
                self.search_form.free_text = v;
                Task::none()
            }
            M::TypeFilterChanged(v) => {
                self.search_form.type_filter = v;
                Task::none()
            }
            M::SourceFilterChanged(v) => {
                self.search_form.source_filter = v;
                Task::none()
            }
            M::RatingFilterChanged(v) => {
                self.search_form.rating_filter = v;
                Task::none()
            }
            M::RecencyFilterChanged(v) => {
                self.search_form.recency_filter = v;
                Task::none()
            }
            M::SortChanged(v) => {
                self.search_form.sort_order = v;
                Task::none()
            }
            M::ToggleAdvancedQuery(v) => {
                self.show_advanced_query = v;
                Task::none()
            }

            // ── search submit / load more ───────────────────────────────
            M::SearchSubmit => {
                let aql = self.search_form.compose_aql();
                self.last_query = aql.clone();
                self.next_offset = 0;
                self.has_more = false;
                self.results.clear();
                self.view_state = ViewState::Results;
                self.is_loading = true;
                self.status_message = Some("Searching…".to_string());
                self.spawn_search(aql, 0)
            }
            M::ResetAndShowLatest => {
                self.search_form = SearchForm::default();
                Task::done(M::SearchSubmit)
            }
            M::LoadMore => {
                if self.is_loading || !self.has_more {
                    return Task::none();
                }
                let aql = self.last_query.clone();
                let offset = self.next_offset;
                self.is_loading = true;
                self.status_message = Some("Loading more…".to_string());
                self.spawn_search(aql, offset)
            }
            M::SearchCompleted(url, result) => {
                if url != self.current_server.url {
                    return Task::none();
                }
                self.is_loading = false;
                match result {
                    Ok(batch) => {
                        // Discard out-of-order responses (user may have changed
                        // the query while a request was in flight).
                        if batch.query != self.last_query {
                            return Task::none();
                        }
                        let count = batch.entries.len();
                        self.has_more = count as u32 >= DEFAULT_PAGE_SIZE;
                        self.next_offset = batch.offset + count as u32;
                        if batch.offset == 0 {
                            self.results = batch.entries;
                        } else {
                            self.results.extend(batch.entries);
                        }
                        self.status_message = Some(format!(
                            "{} entries{}",
                            self.results.len(),
                            if self.has_more {
                                " (more available)"
                            } else {
                                ""
                            }
                        ));
                    }
                    Err(e) => {
                        if !self.handle_auth_error(&e) {
                            self.status_message = Some(format!("Search failed: {}", e));
                        }
                    }
                }
                Task::none()
            }

            // ── saved searches ──────────────────────────────────────────
            M::NewSavedSearchNameChanged(v) => {
                self.new_saved_search_name = v;
                Task::none()
            }
            M::SaveCurrentSearch => {
                let name = self.new_saved_search_name.trim().to_string();
                if name.is_empty() {
                    self.status_message = Some("Name the search first".to_string());
                    return Task::none();
                }
                let aql = self.search_form.compose_aql();
                self.saved_searches.retain(|s| s.name != name);
                self.saved_searches.push(SavedSearch { name, aql });
                self.new_saved_search_name.clear();
                self.persist();
                self.status_message = Some("Search saved".to_string());
                Task::none()
            }
            M::ApplySavedSearch(name) => {
                if let Some(s) = self.saved_searches.iter().find(|s| s.name == name) {
                    self.search_form = SearchForm {
                        free_text: s.aql.clone(),
                        ..Default::default()
                    };
                    self.last_query = s.aql.clone();
                    self.next_offset = 0;
                    self.has_more = false;
                    self.results.clear();
                    self.view_state = ViewState::Results;
                    self.is_loading = true;
                    self.status_message = Some(format!("Running '{}'", name));
                    let aql = s.aql.clone();
                    return self.spawn_search(aql, 0);
                }
                Task::none()
            }
            M::RemoveSavedSearch(name) => {
                self.saved_searches.retain(|s| s.name != name);
                self.persist();
                Task::none()
            }

            // ── favorites ───────────────────────────────────────────────
            M::ShowFavorites => {
                self.view_state = ViewState::Favorites;
                Task::none()
            }
            M::ToggleFavorite(item_id, category_id, name, group) => {
                let key = (item_id.clone(), category_id);
                let server_url = self.current_server.url.clone();
                let same = |f: &Favorite| {
                    f.item_id == key.0
                        && f.category_id == key.1
                        && f.server.as_deref().unwrap_or(DEFAULT_SERVER_URL) == server_url
                };
                let exists = self.favorites.iter().any(same);
                if exists {
                    self.favorites.retain(|f| !same(f));
                    self.status_message = Some("Removed from favorites".to_string());
                } else {
                    self.favorites.push(Favorite {
                        item_id,
                        category_id,
                        name,
                        group,
                        server: if self.on_assembly64() {
                            None
                        } else {
                            Some(server_url)
                        },
                    });
                    self.status_message = Some("Added to favorites".to_string());
                }
                self.persist();
                Task::none()
            }
            M::OpenFavorite(item_id, category_id, name) => {
                // Synthesize an AsmEntry from the persisted fields and load
                // its files. Year/rating/updated aren't persisted — that's
                // fine for the detail view.
                let entry = AsmEntry {
                    item_id: item_id.clone(),
                    category_id,
                    name,
                    group: None,
                    handle: None,
                    year: None,
                    rating: None,
                    site_rating: None,
                    updated: None,
                    released: None,
                    event: None,
                    place: None,
                    compo: None,
                    site_category: None,
                };
                self.selected_entry = Some(entry);
                self.entry_files.clear();
                self.selected_file_id = None;
                self.view_state = ViewState::EntryDetails;
                self.is_loading = true;
                self.status_message = Some("Loading entry…".to_string());
                self.screenshot_handle = None;
                self.screenshot_loading = true;
                let load_files = self.spawn_load_files(item_id.clone(), category_id);
                let load_shot = self.spawn_screenshot(item_id.clone(), category_id);
                let load_meta = self.spawn_metadata(item_id, category_id);
                Task::batch([load_files, load_shot, load_meta])
            }

            // ── external link ───────────────────────────────────────────
            M::OpenInBrowser(url) => {
                if let Err(e) = open::that_detached(&url) {
                    self.status_message = Some(format!("Open failed: {}", e));
                }
                Task::none()
            }

            // ── entry selection ─────────────────────────────────────────
            M::SelectEntry(item_id, category_id) => {
                let entry = self
                    .results
                    .iter()
                    .find(|e| e.item_id == item_id && e.category_id == category_id)
                    .cloned();
                self.selected_entry = entry;
                self.entry_files.clear();
                self.selected_file_id = None;
                self.view_state = ViewState::EntryDetails;
                self.is_loading = true;
                self.status_message = Some("Loading entry…".to_string());
                self.screenshot_handle = None;
                self.screenshot_loading = true;
                let load_files = self.spawn_load_files(item_id.clone(), category_id);
                let load_shot = self.spawn_screenshot(item_id.clone(), category_id);
                let load_meta = self.spawn_metadata(item_id, category_id);
                Task::batch([load_files, load_shot, load_meta])
            }
            M::EntryFilesLoaded(result) => {
                self.is_loading = false;
                match result {
                    Ok(batch) => {
                        // Drop stale responses if user already navigated away.
                        match &self.selected_entry {
                            Some(entry)
                                if entry.item_id == batch.item_id
                                    && entry.category_id == batch.category_id => {}
                            _ => return Task::none(),
                        }
                        let count = batch.files.len();
                        self.entry_files = batch.files;
                        self.status_message = Some(format!("{} file(s)", count));
                    }
                    Err(e) => {
                        if !self.handle_auth_error(&e) {
                            self.status_message = Some(format!("Failed to load files: {}", e));
                        }
                    }
                }
                Task::none()
            }
            M::BackToList => {
                self.selected_entry = None;
                self.entry_files.clear();
                self.selected_file_id = None;
                self.extracted_zip = None;
                self.selected_extracted_file_index = None;
                self.screenshot_handle = None;
                self.screenshot_loading = false;
                self.view_state = if self.results.is_empty() {
                    ViewState::Favorites
                } else {
                    ViewState::Results
                };
                Task::none()
            }

            // ── screenshot ──────────────────────────────────────────────
            M::ScreenshotLoaded(result) => {
                self.screenshot_loading = false;
                self.screenshot_handle = match result {
                    Ok(Some(bytes)) => Some(iced::widget::image::Handle::from_bytes(bytes)),
                    _ => None,
                };
                Task::none()
            }

            // ── files: select / download / run / mount ─────────────────
            M::SelectFile(id) => {
                self.selected_file_id = Some(id);
                Task::none()
            }
            M::DownloadFile(file_id) => {
                let Some(entry) = self.selected_entry.clone() else {
                    return Task::none();
                };
                let Some(file) = self
                    .entry_files
                    .iter()
                    .find(|f| f.file_id == file_id)
                    .cloned()
                else {
                    return Task::none();
                };
                self.is_loading = true;
                self.status_message = Some(format!("Downloading {}…", file.path));
                let cfg = self.client_cfg();
                let out_dir = self.local_category_dir(entry.category_id);
                Task::perform(
                    download_to_disk(cfg, entry, file, out_dir),
                    M::DownloadCompleted,
                )
            }
            M::DownloadCompleted(result) => {
                self.is_loading = false;
                match result {
                    Ok(path) => {
                        self.status_message = Some(format!("Saved to {}", path.display()));
                    }
                    Err(e) => {
                        if !self.handle_auth_error(&e) {
                            self.status_message = Some(format!("Download failed: {}", e));
                        }
                    }
                }
                Task::none()
            }

            M::DownloadAll => {
                let Some(entry) = self.selected_entry.clone() else {
                    return Task::none();
                };
                if self.entry_files.is_empty() {
                    return Task::none();
                }
                self.is_loading = true;
                self.cancel_flag
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                let total = self.entry_files.len();
                self.status_message = Some(format!("Downloading {} files…", total));
                let cfg = self.client_cfg();
                let out_dir = self.local_category_dir(entry.category_id);
                let files = self.entry_files.clone();
                let cancel = self.cancel_flag.clone();
                Task::perform(
                    async move {
                        // Sequential to stay gentle on the shared Assembly64 server,
                        // and so the cancel flag can stop it between files.
                        use std::sync::atomic::Ordering;
                        let mut ok = 0usize;
                        let mut last_err = None;
                        for file in files {
                            if cancel.load(Ordering::SeqCst) {
                                return Err(format!("Cancelled after {} file(s)", ok));
                            }
                            match download_to_disk(
                                cfg.clone(),
                                entry.clone(),
                                file,
                                out_dir.clone(),
                            )
                            .await
                            {
                                Ok(_) => ok += 1,
                                Err(e) => last_err = Some(e),
                            }
                        }
                        if ok == 0 {
                            Err(last_err.unwrap_or_else(|| "No files downloaded".into()))
                        } else {
                            Ok(ok)
                        }
                    },
                    M::DownloadAllCompleted,
                )
            }

            M::DownloadAllCompleted(result) => {
                self.is_loading = false;
                self.status_message = Some(match result {
                    Ok(n) => format!("Downloaded {} file(s)", n),
                    Err(e) => e, // includes the "Cancelled after N" message
                });
                Task::none()
            }

            M::CancelDownloadAll => {
                self.cancel_flag
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                self.status_message = Some("Cancelling…".into());
                Task::none()
            }

            M::RunFile(file_id) => {
                if connection.is_none() {
                    self.status_message = Some("Not connected to Ultimate64".into());
                    return Task::none();
                }
                Task::done(M::CheckDriveBeforeAction(AsmPendingAction::RunFile(
                    file_id,
                )))
            }
            M::DoRunFile(file_id) => self.run_or_mount_file(file_id, None, connection),

            M::RunFileCompleted(result) => {
                self.is_loading = false;
                self.status_message = Some(match result {
                    Ok(s) => s,
                    Err(e) => format!("Run failed: {}", e),
                });
                Task::none()
            }

            M::MountFile(file_id, mode) => {
                if connection.is_none() {
                    self.status_message = Some("Not connected to Ultimate64".into());
                    return Task::none();
                }
                Task::done(M::CheckDriveBeforeAction(AsmPendingAction::MountFile(
                    file_id, mode,
                )))
            }
            M::DoMountFile(file_id, mode) => {
                self.run_or_mount_file(file_id, Some(mode), connection)
            }

            M::MountCompleted(result) => {
                self.is_loading = false;
                self.status_message = Some(match result {
                    Ok(s) => s,
                    Err(e) => format!("Mount failed: {}", e),
                });
                Task::none()
            }

            M::PlayInMusicPlayer(file_id) => {
                let Some(entry) = self.selected_entry.clone() else {
                    return Task::none();
                };
                let Some(file) = self
                    .entry_files
                    .iter()
                    .find(|f| f.file_id == file_id)
                    .cloned()
                else {
                    return Task::none();
                };
                self.is_loading = true;
                self.status_message = Some(format!("Fetching {}…", file.path));
                let cfg = self.client_cfg();
                let out_dir = self.local_category_dir(entry.category_id);
                Task::perform(
                    download_to_disk(cfg, entry, file, out_dir),
                    M::MusicPlayerHandoffReady,
                )
            }

            M::PlayExtractedInMusicPlayer(index) => {
                let Some(extracted) = &self.extracted_zip else {
                    return Task::none();
                };
                let Some(file) = extracted.files.iter().find(|f| f.index == index) else {
                    return Task::none();
                };
                // Already on disk from the ZIP extraction — hand off directly.
                Task::done(M::OpenSidInMusicPlayer(file.path.clone()))
            }

            M::MusicPlayerHandoffReady(result) => {
                self.is_loading = false;
                match result {
                    Ok(path) => {
                        self.status_message = Some("Opening in Music Player…".into());
                        Task::done(M::OpenSidInMusicPlayer(path))
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Failed: {}", e));
                        Task::none()
                    }
                }
            }

            // Handled by `main` (tab switch + Music Player dispatch); no-op here.
            M::OpenSidInMusicPlayer(_) => Task::none(),

            M::SendToDevice(file_id) => {
                let Some(entry) = self.selected_entry.clone() else {
                    return Task::none();
                };
                let Some(file) = self
                    .entry_files
                    .iter()
                    .find(|f| f.file_id == file_id)
                    .cloned()
                else {
                    return Task::none();
                };
                self.is_loading = true;
                self.status_message = Some(format!("Fetching {}…", file.path));
                let cfg = self.client_cfg();
                let out_dir = self.local_category_dir(entry.category_id);
                // Mirror the local Assembly64/<Category>/ layout on the device.
                let subdir = self.device_subdir(entry.category_id);
                Task::perform(
                    async move {
                        let path = download_to_disk(cfg, entry, file, out_dir).await?;
                        Ok::<(PathBuf, String), String>((path, subdir))
                    },
                    M::SendToDeviceReady,
                )
            }

            M::SendExtractedToDevice(index) => {
                let Some(extracted) = &self.extracted_zip else {
                    return Task::none();
                };
                let Some(file) = extracted.files.iter().find(|f| f.index == index) else {
                    return Task::none();
                };
                let subdir = self
                    .selected_entry
                    .as_ref()
                    .map(|e| self.device_subdir(e.category_id))
                    .unwrap_or_else(|| "Assembly64".to_string());
                Task::done(M::UploadToDevice(file.path.clone(), subdir))
            }

            M::SendToDeviceReady(result) => {
                self.is_loading = false;
                match result {
                    Ok((path, subdir)) => {
                        self.status_message = Some("Sending to device…".into());
                        Task::done(M::UploadToDevice(path, subdir))
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Failed: {}", e));
                        Task::none()
                    }
                }
            }

            // Handled by `main` (FTP upload into the Remote pane); no-op here.
            M::UploadToDevice(_, _) => Task::none(),

            // ── drive enable dialog ─────────────────────────────────────
            M::CheckDriveBeforeAction(action) => {
                let drive = self.selected_drive.to_drive_string();
                let host = host.filter(|h| !h.is_empty());
                if let Some(h) = host {
                    self.is_loading = true;
                    self.status_message = Some("Checking drive…".into());
                    Task::perform(
                        crate::file_browser::check_drive_enabled_async(h, drive, password),
                        move |r| M::DriveCheckComplete(r, action.clone()),
                    )
                } else {
                    self.dispatch_action(action)
                }
            }
            M::DriveCheckComplete(result, action) => {
                self.is_loading = false;
                match result {
                    Ok(true) => {
                        self.status_message = None;
                        self.dispatch_action(action)
                    }
                    Ok(false) => {
                        self.drive_enable_dialog = Some((self.selected_drive, action));
                        self.status_message = None;
                        Task::none()
                    }
                    Err(_) => self.dispatch_action(action),
                }
            }
            M::ConfirmEnableDrive => {
                if let Some((drive_opt, action)) = self.drive_enable_dialog.take() {
                    let drive = drive_opt.to_drive_string();
                    if let Some(h) = host {
                        self.is_loading = true;
                        self.status_message = Some(format!(
                            "Enabling Drive {} temporarily…",
                            drive.to_uppercase()
                        ));
                        // Re-store so EnableDriveComplete can dispatch.
                        self.drive_enable_dialog = Some((drive_opt, action));
                        Task::perform(
                            crate::file_browser::enable_drive_async(h, drive, password),
                            M::EnableDriveComplete,
                        )
                    } else {
                        Task::none()
                    }
                } else {
                    Task::none()
                }
            }
            M::CancelEnableDrive => {
                self.drive_enable_dialog = None;
                self.status_message = Some("Cancelled".into());
                Task::none()
            }
            M::EnableDriveComplete(result) => {
                self.is_loading = false;
                match result {
                    Ok(()) => {
                        self.status_message = Some("Drive enabled (reboot to restore)".into());
                        if let Some((_, action)) = self.drive_enable_dialog.take() {
                            return self.dispatch_action(action);
                        }
                    }
                    Err(e) => {
                        self.drive_enable_dialog = None;
                        self.status_message = Some(format!("Enable failed: {}", e));
                    }
                }
                Task::none()
            }

            M::DriveSelected(d) => {
                self.selected_drive = d;
                Task::none()
            }
            M::FilterChanged(f) => {
                self.file_filter = f;
                Task::none()
            }

            // ── ZIP ─────────────────────────────────────────────────────
            M::ExtractZip(file_id) => {
                let Some(entry) = self.selected_entry.clone() else {
                    return Task::none();
                };
                let Some(file) = self
                    .entry_files
                    .iter()
                    .find(|f| f.file_id == file_id)
                    .cloned()
                else {
                    return Task::none();
                };
                if !crate::file_types::is_zip_file(&file.ext()) {
                    self.status_message = Some("Not a ZIP file".into());
                    return Task::none();
                }
                self.is_loading = true;
                self.status_message = Some(format!("Extracting {}…", file.path));
                let cfg = self.client_cfg();
                let safe_name = sanitize_filename(&file.path);
                let zip_stem = std::path::Path::new(&safe_name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(sanitize_dirname)
                    .unwrap_or_else(|| "extracted".to_string());
                let target = self.local_category_dir(entry.category_id).join(zip_stem);
                Task::perform(
                    async move {
                        let client = cfg.build().map_err(|e| e.to_string())?;
                        let bytes = tokio::time::timeout(
                            tokio::time::Duration::from_secs(DOWNLOAD_TIMEOUT_SECS),
                            client.download(&entry.item_id, entry.category_id, file.file_id),
                        )
                        .await
                        .map_err(|_| "Download timed out".to_string())?
                        .map_err(|e| e.to_string())?;
                        // 60s hard cap on the actual extraction. The PRG
                        // bytes are already bounded by upstream download
                        // size; this timeout protects against slow storage
                        // / tens-of-thousands-of-entries pathological ZIPs.
                        tokio::time::timeout(
                            std::time::Duration::from_secs(60),
                            tokio::task::spawn_blocking(move || {
                                extract_zip_to_dir(&bytes, &safe_name, &target)
                                    .map_err(|e| e.to_string())
                            }),
                        )
                        .await
                        .map_err(|_| "ZIP extraction timed out after 60s".to_string())?
                        .map_err(|e| format!("Task error: {}", e))?
                    },
                    M::ZipExtracted,
                )
            }
            M::ZipExtracted(result) => {
                self.is_loading = false;
                match result {
                    Ok(extracted) => {
                        let count = extracted.files.len();
                        let runnable = runnable_extracted_files(&extracted.files).len();
                        self.status_message =
                            Some(format!("Extracted {} ({} runnable)", count, runnable));
                        self.extracted_zip = Some(extracted);
                        self.selected_extracted_file_index = None;
                        self.view_state = ViewState::ZipContents;
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Extraction failed: {}", e));
                    }
                }
                Task::none()
            }
            M::SelectExtractedFile(i) => {
                self.selected_extracted_file_index = Some(i);
                Task::none()
            }
            M::RunExtractedFile(i) => {
                if connection.is_none() {
                    self.status_message = Some("Not connected".into());
                    return Task::none();
                }
                Task::done(M::CheckDriveBeforeAction(
                    AsmPendingAction::RunExtractedFile(i),
                ))
            }
            M::DoRunExtractedFile(i) => self.run_or_mount_extracted(i, None, connection),
            M::RunExtractedFileCompleted(r) => {
                self.is_loading = false;
                self.status_message = Some(match r {
                    Ok(s) => s,
                    Err(e) => format!("Run failed: {}", e),
                });
                Task::none()
            }
            M::MountExtractedFile(i, mode) => {
                if connection.is_none() {
                    self.status_message = Some("Not connected".into());
                    return Task::none();
                }
                Task::done(M::CheckDriveBeforeAction(
                    AsmPendingAction::MountExtractedFile(i, mode),
                ))
            }
            M::DoMountExtractedFile(i, mode) => {
                self.run_or_mount_extracted(i, Some(mode), connection)
            }
            M::MountExtractedFileCompleted(r) => {
                self.is_loading = false;
                self.status_message = Some(match r {
                    Ok(s) => s,
                    Err(e) => format!("Mount failed: {}", e),
                });
                Task::none()
            }
            M::CloseZipView => {
                self.extracted_zip = None;
                self.selected_extracted_file_index = None;
                self.view_state = ViewState::EntryDetails;
                Task::none()
            }
        }
    }

    // -------------------------------------------------------------------------
    // Spawn helpers
    // -------------------------------------------------------------------------

    fn spawn_search(&self, query: String, offset: u32) -> Task<Assembly64BrowserMessage> {
        let cfg = self.client_cfg();
        let url = self.current_server.url.clone();
        Task::perform(
            async move {
                let client = cfg.build().map_err(|e| e.to_string())?;
                let result = tokio::time::timeout(
                    tokio::time::Duration::from_secs(HTTP_TIMEOUT_SECS),
                    client.search(&query, offset, DEFAULT_PAGE_SIZE),
                )
                .await
                .map_err(|_| "Search timed out".to_string())?;
                match result {
                    Ok(entries) => Ok(SearchResultsBatch {
                        query,
                        offset,
                        entries,
                    }),
                    Err(AssemblyError::AqlSyntax) => {
                        Err("AQL syntax error — check your query".to_string())
                    }
                    Err(e) => Err(e.to_string()),
                }
            },
            move |r| Assembly64BrowserMessage::SearchCompleted(url.clone(), r),
        )
    }

    fn spawn_load_files(
        &self,
        item_id: String,
        category_id: u16,
    ) -> Task<Assembly64BrowserMessage> {
        let cfg = self.client_cfg();
        let id_for_response = item_id.clone();
        Task::perform(
            async move {
                let client = cfg.build().map_err(|e| e.to_string())?;
                let files = tokio::time::timeout(
                    tokio::time::Duration::from_secs(HTTP_TIMEOUT_SECS),
                    client.list_files(&item_id, category_id),
                )
                .await
                .map_err(|_| "Listing timed out".to_string())?
                .map_err(|e| e.to_string())?;
                Ok(EntryFilesBatch {
                    item_id: id_for_response,
                    category_id,
                    files,
                })
            },
            Assembly64BrowserMessage::EntryFilesLoaded,
        )
    }

    fn spawn_screenshot(
        &self,
        item_id: String,
        category_id: u16,
    ) -> Task<Assembly64BrowserMessage> {
        // CSDB screenshots are looked up by Assembly64's CSDB-bound
        // category ids; on a home server those ids mean something else.
        if !self.on_assembly64() {
            return Task::done(Assembly64BrowserMessage::ScreenshotLoaded(Ok(None)));
        }
        let user_agent = self.user_agent.clone();
        Task::perform(
            async move {
                let client = crate::net_utils::build_external_client(&user_agent, 15)
                    .map_err(|e| e.to_string())?;
                crate::csdb_screenshots::fetch_screenshot(&client, &item_id, category_id)
                    .await
                    .map_err(|e| e.to_string())
            },
            Assembly64BrowserMessage::ScreenshotLoaded,
        )
    }

    fn spawn_metadata(&self, item_id: String, category_id: u16) -> Task<Assembly64BrowserMessage> {
        let cfg = self.client_cfg();
        Task::perform(
            async move {
                let client = cfg.build().map_err(|e| e.to_string())?;
                client
                    .metadata(&item_id, category_id)
                    .await
                    .map_err(|e| e.to_string())
            },
            Assembly64BrowserMessage::EntryMetadataLoaded,
        )
    }

    fn dispatch_action(&self, action: AsmPendingAction) -> Task<Assembly64BrowserMessage> {
        use Assembly64BrowserMessage as M;
        match action {
            AsmPendingAction::RunFile(id) => Task::done(M::DoRunFile(id)),
            AsmPendingAction::MountFile(id, mode) => Task::done(M::DoMountFile(id, mode)),
            AsmPendingAction::RunExtractedFile(i) => Task::done(M::DoRunExtractedFile(i)),
            AsmPendingAction::MountExtractedFile(i, mode) => {
                Task::done(M::DoMountExtractedFile(i, mode))
            }
        }
    }

    /// Run-or-mount path used for both Run buttons (mount=None) and Mount
    /// buttons (mount=Some(mode)). Downloads the file, then on the device:
    /// - PRG → run_prg, CRT → run_crt, SID → sid_play
    /// - Disk image → write to temp, mount, optional reset+autoload
    fn run_or_mount_file(
        &mut self,
        file_id: u64,
        mount: Option<MountMode>,
        connection: Option<Arc<Mutex<dyn RemoteDevice>>>,
    ) -> Task<Assembly64BrowserMessage> {
        let Some(entry) = self.selected_entry.clone() else {
            return Task::none();
        };
        let Some(file) = self
            .entry_files
            .iter()
            .find(|f| f.file_id == file_id)
            .cloned()
        else {
            return Task::none();
        };
        let Some(conn) = connection else {
            self.status_message = Some("Not connected".into());
            return Task::none();
        };
        let cfg = self.client_cfg();
        let drive = self.selected_drive.to_drive_string();
        let device_num = self.selected_drive.device_number().to_string();
        self.is_loading = true;
        let action = if mount.is_some() {
            "Mounting"
        } else {
            "Running"
        };
        self.status_message = Some(format!("{} {}…", action, file.path));
        let result_msg: fn(Result<String, String>) -> Assembly64BrowserMessage = if mount.is_some()
        {
            Assembly64BrowserMessage::MountCompleted
        } else {
            Assembly64BrowserMessage::RunFileCompleted
        };
        Task::perform(
            async move {
                let client = cfg.build().map_err(|e| e.to_string())?;
                let bytes = tokio::time::timeout(
                    tokio::time::Duration::from_secs(DOWNLOAD_TIMEOUT_SECS),
                    client.download(&entry.item_id, entry.category_id, file.file_id),
                )
                .await
                .map_err(|_| "Download timed out".to_string())?
                .map_err(|e| e.to_string())?;

                let ext = file.ext();
                let safe_name = sanitize_filename(&file.path);

                tokio::time::timeout(
                    tokio::time::Duration::from_secs(60),
                    tokio::task::spawn_blocking(move || -> Result<String, String> {
                        let conn = conn.lock().unwrap();
                        match (mount, ext.as_str()) {
                            (Some(mode), "d64" | "d71" | "d81" | "g64") => {
                                let temp = std::env::temp_dir().join(&safe_name);
                                std::fs::write(&temp, &bytes)
                                    .map_err(|e| format!("temp write: {}", e))?;
                                let mode = match mode {
                                    MountMode::ReadOnly => ultimate64::drives::MountMode::ReadOnly,
                                    MountMode::ReadWrite => {
                                        ultimate64::drives::MountMode::ReadWrite
                                    }
                                };
                                conn.mount_disk_image(&temp, drive, mode, false)
                                    .map_err(|e| format!("mount: {}", e))?;
                                Ok(format!("Mounted: {}", safe_name))
                            }
                            (Some(_), _) => Err("Only disk images can be mounted".into()),
                            (None, "prg") => conn
                                .run_prg(&bytes)
                                .map(|_| format!("Running: {}", safe_name))
                                .map_err(|e| e.to_string()),
                            (None, "crt") => conn
                                .run_crt(&bytes)
                                .map(|_| format!("Running cartridge: {}", safe_name))
                                .map_err(|e| e.to_string()),
                            (None, "sid") => conn
                                .sid_play(&bytes, None)
                                .map(|_| format!("Playing: {}", safe_name))
                                .map_err(|e| e.to_string()),
                            (None, "d64" | "d71" | "d81" | "g64") => {
                                // Fast path: a single-PRG disk runs directly.
                                if let Some((_, prg)) =
                                    crate::disk_image::extract_single_prg(&bytes)
                                {
                                    conn.run_prg(&prg).map_err(|e| format!("run: {}", e))?;
                                    return Ok(format!("Running: {}", safe_name));
                                }
                                // Multi-file disk: mount read-only, then boot by
                                // DMA-loading the first PRG (keyboard fallback for GCR).
                                let temp = std::env::temp_dir().join(&safe_name);
                                std::fs::write(&temp, &bytes)
                                    .map_err(|e| format!("temp write: {}", e))?;
                                conn.mount_disk_image(
                                    &temp,
                                    drive,
                                    ultimate64::drives::MountMode::ReadOnly,
                                    false,
                                )
                                .map_err(|e| format!("mount: {}", e))?;
                                crate::run_ops::boot_mounted_disk(
                                    &*conn,
                                    &device_num,
                                    Some(&bytes),
                                )?;
                                Ok(format!("Running disk: {}", safe_name))
                            }
                            (None, other) => Err(format!("Unsupported file type: {}", other)),
                        }
                    }),
                )
                .await
                .map_err(|_| "Operation timed out".to_string())?
                .map_err(|e| format!("Task error: {}", e))?
            },
            result_msg,
        )
    }

    /// Same shape as `run_or_mount_file` but for files already extracted to disk.
    fn run_or_mount_extracted(
        &mut self,
        index: usize,
        mount: Option<MountMode>,
        connection: Option<Arc<Mutex<dyn RemoteDevice>>>,
    ) -> Task<Assembly64BrowserMessage> {
        let Some(extracted) = &self.extracted_zip else {
            return Task::none();
        };
        let Some(file) = extracted.files.iter().find(|f| f.index == index).cloned() else {
            return Task::none();
        };
        let Some(conn) = connection else {
            self.status_message = Some("Not connected".into());
            return Task::none();
        };
        self.is_loading = true;
        let action = if mount.is_some() {
            "Mounting"
        } else {
            "Running"
        };
        self.status_message = Some(format!("{} {}…", action, file.filename));
        let drive = self.selected_drive.to_drive_string();
        let device_num = self.selected_drive.device_number().to_string();
        let result_msg: fn(Result<String, String>) -> Assembly64BrowserMessage = if mount.is_some()
        {
            Assembly64BrowserMessage::MountExtractedFileCompleted
        } else {
            Assembly64BrowserMessage::RunExtractedFileCompleted
        };
        Task::perform(
            async move {
                let path = file.path.clone();
                let filename = file.filename.clone();
                let ext = file.ext.clone();
                tokio::time::timeout(
                    tokio::time::Duration::from_secs(60),
                    tokio::task::spawn_blocking(move || -> Result<String, String> {
                        let conn = conn.lock().unwrap();
                        let data = std::fs::read(&path).map_err(|e| format!("read: {}", e))?;
                        match (mount, ext.as_str()) {
                            (Some(mode), "d64" | "d71" | "d81" | "g64") => {
                                let mode = match mode {
                                    MountMode::ReadOnly => ultimate64::drives::MountMode::ReadOnly,
                                    MountMode::ReadWrite => {
                                        ultimate64::drives::MountMode::ReadWrite
                                    }
                                };
                                conn.mount_disk_image(&path, drive, mode, false)
                                    .map_err(|e| format!("mount: {}", e))?;
                                Ok(format!("Mounted: {}", filename))
                            }
                            (Some(_), _) => Err("Only disk images can be mounted".into()),
                            (None, "prg") => conn
                                .run_prg(&data)
                                .map(|_| format!("Running: {}", filename))
                                .map_err(|e| e.to_string()),
                            (None, "crt") => conn
                                .run_crt(&data)
                                .map(|_| format!("Running cartridge: {}", filename))
                                .map_err(|e| e.to_string()),
                            (None, "sid") => conn
                                .sid_play(&data, None)
                                .map(|_| format!("Playing: {}", filename))
                                .map_err(|e| e.to_string()),
                            (None, "d64" | "d71" | "d81" | "g64") => {
                                // Fast path: a single-PRG disk runs directly.
                                if let Some((_, prg)) = crate::disk_image::extract_single_prg(&data)
                                {
                                    conn.run_prg(&prg).map_err(|e| format!("run: {}", e))?;
                                    return Ok(format!("Running: {}", filename));
                                }
                                conn.mount_disk_image(
                                    &path,
                                    drive,
                                    ultimate64::drives::MountMode::ReadOnly,
                                    false,
                                )
                                .map_err(|e| format!("mount: {}", e))?;
                                crate::run_ops::boot_mounted_disk(
                                    &*conn,
                                    &device_num,
                                    Some(&data),
                                )?;
                                Ok(format!("Running disk: {}", filename))
                            }
                            (None, other) => Err(format!("Unsupported file type: {}", other)),
                        }
                    }),
                )
                .await
                .map_err(|_| "Operation timed out".to_string())?
                .map_err(|e| format!("Task error: {}", e))?
            },
            result_msg,
        )
    }

    // -------------------------------------------------------------------------
    // view
    // -------------------------------------------------------------------------

    pub fn view(
        &self,
        font_size: u32,
        is_connected: bool,
    ) -> Element<'_, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);

        let search_bar = self.view_search_bar(font_size);

        let content: Element<'_, Assembly64BrowserMessage> = match self.view_state {
            ViewState::Results => self.view_results(font_size),
            ViewState::EntryDetails => self.view_entry_details(font_size, is_connected),
            ViewState::ZipContents => self.view_zip_contents(font_size, is_connected),
            ViewState::Favorites => self.view_favorites(font_size),
        };

        let status = if self.is_loading {
            text(self.status_message.as_deref().unwrap_or("Loading…")).size(fs.small)
        } else if let Some(msg) = &self.status_message {
            text(msg).size(fs.small)
        } else {
            text("Ready").size(fs.small)
        };

        let connection_status = if is_connected {
            text("● Connected")
                .size(fs.small)
                .style(crate::styles::fg(iced::Color::from_rgb(0.2, 0.8, 0.2)))
        } else {
            text("○ Not connected")
                .size(fs.small)
                .style(crate::styles::fg(iced::Color::from_rgb(0.8, 0.5, 0.2)))
        };

        let status_bar = row![status, Space::new().width(Length::Fill), connection_status]
            .spacing(10)
            .align_y(iced::Alignment::Center);

        if let Some(dialog) = &self.auth_dialog {
            let can_submit = !dialog.username.trim().is_empty();
            let submit = button(text("Log in").size(fs.small)).padding([5, 15]);
            let submit = if can_submit {
                submit.on_press(Assembly64BrowserMessage::AuthSubmit)
            } else {
                submit
            };
            let mut user_input = text_input("Username", &dialog.username)
                .on_input(Assembly64BrowserMessage::AuthUsernameChanged)
                .padding(6)
                .size(fs.normal)
                .width(Length::Fixed(260.0));
            let mut pass_input = text_input("Password", &dialog.password)
                .on_input(Assembly64BrowserMessage::AuthPasswordChanged)
                .secure(true)
                .padding(6)
                .size(fs.normal)
                .width(Length::Fixed(260.0));
            if can_submit {
                user_input = user_input.on_submit(Assembly64BrowserMessage::AuthSubmit);
                pass_input = pass_input.on_submit(Assembly64BrowserMessage::AuthSubmit);
            }
            let mut body = column![
                text(format!("{} requires a login", self.current_server.name)).size(fs.normal),
                // Read-only: shows which server the credentials go to. No
                // `on_input`, so iced renders it disabled.
                text_input("Server", &self.current_server.url)
                    .padding(6)
                    .size(fs.normal)
                    .width(Length::Fixed(260.0)),
            ]
            .spacing(8);
            if dialog.failed {
                body = body.push(
                    text("Wrong username or password — try again.")
                        .size(fs.small)
                        .style(crate::styles::fg(iced::Color::from_rgb(0.9, 0.4, 0.4))),
                );
            }
            body = body.push(user_input).push(pass_input).push(
                checkbox(dialog.remember)
                    .on_toggle(Assembly64BrowserMessage::AuthRememberToggled)
                    .label("Remember on this computer (stored unencrypted)")
                    .text_size(fs.small),
            );
            if self.current_server.url.starts_with("http://") {
                body = body.push(
                    text("This server uses plain HTTP — the password is sent unencrypted.")
                        .size(fs.tiny)
                        .style(crate::styles::fg(iced::Color::from_rgb(0.85, 0.65, 0.3))),
                );
            }
            body = body.push(
                row![
                    submit,
                    button(text("Cancel").size(fs.small))
                        .on_press(Assembly64BrowserMessage::AuthCancel)
                        .padding([5, 15]),
                ]
                .spacing(10),
            );
            let dialog = container(body.padding(20))
                .style(container::bordered_box)
                .width(Length::Fill);
            return column![
                search_bar,
                rule::horizontal(1),
                dialog,
                Space::new().height(Length::Fill),
                rule::horizontal(1),
                status_bar
            ]
            .spacing(5)
            .padding(5)
            .into();
        }

        if let Some((drive_opt, _)) = &self.drive_enable_dialog {
            let drive_letter = drive_opt.to_drive_string().to_uppercase();
            let drive_num = drive_opt.device_number();
            let dialog = container(
                column![
                    text(format!(
                        "Drive {} (device {}) is currently disabled.",
                        drive_letter, drive_num
                    ))
                    .size(fs.normal),
                    text("Enable temporarily? (reboot restores original settings)").size(fs.small),
                    row![
                        button(text(format!("Enable Drive {}", drive_letter)).size(fs.small))
                            .on_press(Assembly64BrowserMessage::ConfirmEnableDrive)
                            .padding([5, 15]),
                        button(text("Cancel").size(fs.small))
                            .on_press(Assembly64BrowserMessage::CancelEnableDrive)
                            .padding([5, 15]),
                    ]
                    .spacing(10),
                ]
                .spacing(12)
                .padding(20),
            )
            .style(container::bordered_box)
            .width(Length::Fill);
            return column![
                search_bar,
                rule::horizontal(1),
                dialog,
                rule::horizontal(1),
                status_bar
            ]
            .spacing(5)
            .padding(5)
            .into();
        }

        column![
            search_bar,
            rule::horizontal(1),
            content,
            rule::horizontal(1),
            status_bar
        ]
        .spacing(5)
        .padding(5)
        .into()
    }

    fn view_search_bar(&self, font_size: u32) -> Element<'_, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);

        let primary_row = row![
            tooltip(
                pick_list(
                    self.servers.clone(),
                    Some(self.current_server.clone()),
                    Assembly64BrowserMessage::ServerSelected,
                )
                .text_size(fs.normal)
                .width(Length::Fixed(170.0)),
                "Server to search: Assembly64 or a public home server",
                tooltip::Position::Bottom,
            )
            .style(container::bordered_box),
            text_input(
                &format!("Search {}…", self.current_server.name),
                &self.search_form.free_text
            )
            .on_input(Assembly64BrowserMessage::FreeTextChanged)
            .on_submit(Assembly64BrowserMessage::SearchSubmit)
            .padding(8)
            .size(fs.normal)
            .width(Length::FillPortion(3)),
            pick_list(
                self.presets.types.clone(),
                Some(self.search_form.type_filter.clone()),
                Assembly64BrowserMessage::TypeFilterChanged,
            )
            .text_size(fs.normal)
            .width(Length::Fixed(140.0)),
            pick_list(
                self.presets.sources.clone(),
                Some(self.search_form.source_filter.clone()),
                Assembly64BrowserMessage::SourceFilterChanged,
            )
            .text_size(fs.normal)
            .width(Length::Fixed(160.0)),
            pick_list(
                RatingFilter::ALL.to_vec(),
                Some(self.search_form.rating_filter),
                Assembly64BrowserMessage::RatingFilterChanged,
            )
            .text_size(fs.normal)
            .width(Length::Fixed(110.0)),
            pick_list(
                RecencyFilter::ALL.to_vec(),
                Some(self.search_form.recency_filter),
                Assembly64BrowserMessage::RecencyFilterChanged,
            )
            .text_size(fs.normal)
            .width(Length::Fixed(110.0)),
            pick_list(
                SortOrder::ALL.to_vec(),
                Some(self.search_form.sort_order),
                Assembly64BrowserMessage::SortChanged,
            )
            .text_size(fs.normal)
            .width(Length::Fixed(140.0)),
            tooltip(
                button(text("Search").size(fs.normal))
                    .on_press(Assembly64BrowserMessage::SearchSubmit)
                    .padding([8, 12]),
                "Run search",
                tooltip::Position::Bottom,
            )
            .style(container::bordered_box),
            tooltip(
                button(text("Latest").size(fs.normal))
                    .on_press(Assembly64BrowserMessage::ResetAndShowLatest)
                    .padding([8, 12]),
                "Clear filters and show the most recent entries",
                tooltip::Position::Bottom,
            )
            .style(container::bordered_box),
            tooltip(
                button(text("★").size(fs.normal))
                    .on_press(Assembly64BrowserMessage::ShowFavorites)
                    .padding([8, 10]),
                "Favorites",
                tooltip::Position::Bottom,
            )
            .style(container::bordered_box),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        let saved_row = self.view_saved_searches_row(font_size);

        let advanced_toggle = row![checkbox(self.show_advanced_query)
            .on_toggle(Assembly64BrowserMessage::ToggleAdvancedQuery)
            .label("Advanced query")
            .text_size(fs.tiny),]
        .padding([0, 4]);

        let advanced_block: Element<'_, Assembly64BrowserMessage> = if self.show_advanced_query {
            let composed = self.search_form.compose_aql();
            container(
                column![
                    text(format!("AQL: {}", if composed.is_empty() { "(empty)" } else { &composed }))
                        .size(fs.tiny)
                        .style(crate::styles::fg(iced::Color::from_rgb(0.55, 0.55, 0.6))),
                    text("Tip: type a `:` in the search box to enter raw AQL (e.g. `group:fairlight`).")
                        .size(fs.tiny)
                        .style(crate::styles::fg(iced::Color::from_rgb(0.45, 0.45, 0.5))),
                ]
                .spacing(2)
                .padding([4, 8]),
            )
            .into()
        } else {
            Space::new().height(0).into()
        };

        column![primary_row, saved_row, advanced_toggle, advanced_block]
            .spacing(4)
            .into()
    }

    fn view_saved_searches_row(&self, font_size: u32) -> Element<'_, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);

        let mut chips: Vec<Element<'_, Assembly64BrowserMessage>> = Vec::new();
        chips.push(text("Saved:").size(fs.tiny).into());

        if self.saved_searches.is_empty() {
            chips.push(
                text("(none)")
                    .size(fs.tiny)
                    .style(crate::styles::fg(iced::Color::from_rgb(0.5, 0.5, 0.6)))
                    .into(),
            );
        } else {
            for s in &self.saved_searches {
                let name = s.name.clone();
                let remove_name = s.name.clone();
                chips.push(
                    button(text(&s.name).size(fs.tiny))
                        .on_press(Assembly64BrowserMessage::ApplySavedSearch(name))
                        .padding([2, 6])
                        .into(),
                );
                chips.push(
                    button(text("×").size(fs.tiny))
                        .on_press(Assembly64BrowserMessage::RemoveSavedSearch(remove_name))
                        .padding([2, 4])
                        .style(button::text)
                        .into(),
                );
            }
        }

        chips.push(Space::new().width(15).into());
        chips.push(
            text_input("Name…", &self.new_saved_search_name)
                .on_input(Assembly64BrowserMessage::NewSavedSearchNameChanged)
                .on_submit(Assembly64BrowserMessage::SaveCurrentSearch)
                .padding(4)
                .size(fs.tiny)
                .width(Length::Fixed(120.0))
                .into(),
        );
        chips.push(
            button(text("Save current").size(fs.tiny))
                .on_press(Assembly64BrowserMessage::SaveCurrentSearch)
                .padding([2, 8])
                .into(),
        );

        row(chips)
            .spacing(4)
            .align_y(iced::Alignment::Center)
            .into()
    }

    fn view_results(&self, font_size: u32) -> Element<'_, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);

        if self.results.is_empty() {
            let placeholder = if self.is_loading {
                "Loading…"
            } else if !self.last_query.is_empty() {
                "No results — try different filters."
            } else {
                "Type a search and pick filters, or click Search to load the latest entries."
            };
            return container(text(placeholder).size(fs.normal))
                .width(Length::Fill)
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill)
                .padding(20)
                .into();
        }

        let header = row![
            text("Results").size(fs.large),
            Space::new().width(Length::Fill),
            text(format!(
                "{} {}{}",
                self.results.len(),
                if self.results.len() == 1 {
                    "entry"
                } else {
                    "entries"
                },
                if self.has_more { " (+ more)" } else { "" }
            ))
            .size(fs.small),
        ]
        .align_y(iced::Alignment::Center);

        let col_header = row![
            text("Name")
                .size(fs.tiny)
                .width(Length::Fixed(280.0))
                .style(crate::styles::fg(muted_color())),
            text("Group")
                .size(fs.tiny)
                .width(Length::Fixed(160.0))
                .style(crate::styles::fg(muted_color())),
            text("Year")
                .size(fs.tiny)
                .width(Length::Fixed(50.0))
                .style(crate::styles::fg(muted_color())),
            text("Rating")
                .size(fs.tiny)
                .width(Length::Fixed(140.0))
                .style(crate::styles::fg(muted_color())),
            text("Source")
                .size(fs.tiny)
                .width(Length::Fixed(150.0))
                .style(crate::styles::fg(muted_color())),
            text("Added")
                .size(fs.tiny)
                .width(Length::Fill)
                .style(crate::styles::fg(muted_color())),
            Space::new().width(Length::Fixed(110.0)),
        ]
        .spacing(5)
        .padding([2, 0]);

        let mut items: Vec<Element<'_, Assembly64BrowserMessage>> = Vec::new();
        for entry in &self.results {
            items.push(self.view_result_row(entry, font_size));
            items.push(rule::horizontal(1).into());
        }
        if self.has_more {
            items.push(
                container(
                    button(
                        text(if self.is_loading {
                            "Loading…"
                        } else {
                            "Load more"
                        })
                        .size(fs.normal),
                    )
                    .on_press(Assembly64BrowserMessage::LoadMore)
                    .padding([6, 18]),
                )
                .width(Length::Fill)
                .center_x(Length::Fill)
                .padding(8)
                .into(),
            );
        }

        let list = scrollable(
            Column::with_children(items)
                .spacing(0)
                .padding(iced::Padding::ZERO.right(12)),
        )
        .height(Length::Fill);

        column![
            header,
            rule::horizontal(1),
            col_header,
            rule::horizontal(1),
            list
        ]
        .spacing(5)
        .into()
    }

    fn view_result_row<'a>(
        &'a self,
        entry: &'a AsmEntry,
        font_size: u32,
    ) -> Element<'a, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);

        let is_fav = self.favorites.iter().any(|f| {
            f.item_id == entry.item_id
                && f.category_id == entry.category_id
                && self.is_current_server_favorite(f)
        });
        let star_icon = if is_fav { "★" } else { "☆" };

        let name_display = truncate(&entry.name, NAME_DISPLAY_CAP);
        let group_display = entry
            .group
            .as_deref()
            .map(|g| truncate(g, GROUP_DISPLAY_CAP))
            .unwrap_or_default();
        let year_display = entry.year.map(|y| y.to_string()).unwrap_or_default();
        let stars = rating_stars(entry.rating);
        let source = self.category_registry.label(entry.category_id);
        let updated = entry.updated.clone().unwrap_or_default();

        let item_id = entry.item_id.clone();
        let cat_id = entry.category_id;

        let mut row_widget = row![
            tooltip(
                button(text(name_display).size(fs.normal))
                    .on_press(Assembly64BrowserMessage::SelectEntry(
                        item_id.clone(),
                        cat_id,
                    ))
                    .padding([4, 8])
                    .width(Length::Fixed(280.0))
                    .style(button::text),
                text(&entry.name).size(fs.normal),
                tooltip::Position::Top,
            )
            .style(container::bordered_box),
            text(group_display)
                .size(fs.tiny)
                .width(Length::Fixed(160.0))
                .style(crate::styles::fg(iced::Color::from_rgb(0.5, 0.7, 0.9))),
            text(year_display)
                .size(fs.tiny)
                .width(Length::Fixed(50.0))
                .style(crate::styles::fg(iced::Color::from_rgb(0.7, 0.7, 0.5))),
            text(stars)
                .size(fs.tiny)
                .width(Length::Fixed(140.0))
                .style(crate::styles::fg(iced::Color::from_rgb(0.85, 0.7, 0.2))),
            text(source)
                .size(fs.tiny)
                .width(Length::Fixed(150.0))
                .style(crate::styles::fg(self.source_color(entry.category_id))),
            text(updated)
                .size(fs.tiny)
                .width(Length::Fill)
                .style(crate::styles::fg(iced::Color::from_rgb(0.6, 0.6, 0.6))),
            tooltip(
                button(text(star_icon).size(fs.small))
                    .on_press(Assembly64BrowserMessage::ToggleFavorite(
                        item_id.clone(),
                        cat_id,
                        entry.name.clone(),
                        entry.group.clone(),
                    ))
                    .padding([4, 8])
                    .style(button::text),
                if is_fav {
                    "Remove from favorites"
                } else {
                    "Add to favorites"
                },
                tooltip::Position::Left,
            )
            .style(container::bordered_box),
            tooltip(
                button(text("Open").size(fs.small))
                    .on_press(Assembly64BrowserMessage::SelectEntry(item_id, cat_id))
                    .padding([4, 10]),
                "Show files for this entry",
                tooltip::Position::Left,
            )
            .style(container::bordered_box),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center)
        .padding([4, 0]);

        // CSDB scene-comments link for CSDB-derived entries. Reserve a
        // fixed-width slot for non-CSDB entries too so the ★/Open columns
        // line up vertically across rows of mixed sources.
        const CSDB_COL_WIDTH: f32 = 60.0;
        if let Some(url) = self.csdb_url(entry) {
            row_widget = row_widget.push(
                tooltip(
                    button(text("CSDB").size(fs.tiny))
                        .on_press(Assembly64BrowserMessage::OpenInBrowser(url))
                        .padding([4, 6])
                        .width(Length::Fixed(CSDB_COL_WIDTH))
                        .style(button::text),
                    "Open release page on csdb.dk",
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        } else {
            row_widget = row_widget.push(Space::new().width(Length::Fixed(CSDB_COL_WIDTH)));
        }

        row_widget.into()
    }

    fn view_favorites(&self, font_size: u32) -> Element<'_, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);

        let favorites: Vec<&Favorite> = self
            .favorites
            .iter()
            .filter(|f| self.is_current_server_favorite(f))
            .collect();
        if favorites.is_empty() {
            return container(
                column![
                    text("Favorites").size(fs.large),
                    Space::new().height(20),
                    text("No favorites yet — click the ☆ next to a result to add one.")
                        .size(fs.normal),
                ]
                .spacing(8)
                .align_x(iced::Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .padding(20)
            .into();
        }

        let header = row![
            text(format!(
                "Favorites on {} ({})",
                self.current_server.name,
                favorites.len()
            ))
            .size(fs.large),
            Space::new().width(Length::Fill),
        ]
        .align_y(iced::Alignment::Center);

        let mut items: Vec<Element<'_, Assembly64BrowserMessage>> = Vec::new();
        for fav in favorites {
            let item_id = fav.item_id.clone();
            let cat_id = fav.category_id;
            let name = fav.name.clone();
            let group = fav.group.clone();

            let group_display = group.as_deref().unwrap_or("");
            let label = self.category_registry.label(cat_id);

            let row_w = row![
                tooltip(
                    button(text(truncate(&fav.name, NAME_DISPLAY_CAP)).size(fs.normal))
                        .on_press(Assembly64BrowserMessage::OpenFavorite(
                            item_id.clone(),
                            cat_id,
                            name.clone(),
                        ))
                        .padding([4, 8])
                        .width(Length::Fixed(320.0))
                        .style(button::text),
                    text(&fav.name).size(fs.normal),
                    tooltip::Position::Top,
                )
                .style(container::bordered_box),
                text(group_display.to_string())
                    .size(fs.tiny)
                    .width(Length::Fixed(180.0))
                    .style(crate::styles::fg(iced::Color::from_rgb(0.5, 0.7, 0.9))),
                text(label.to_string())
                    .size(fs.tiny)
                    .width(Length::Fixed(160.0))
                    .style(crate::styles::fg(self.source_color(cat_id))),
                Space::new().width(Length::Fill),
                tooltip(
                    button(text("Open").size(fs.small))
                        .on_press(Assembly64BrowserMessage::OpenFavorite(
                            item_id.clone(),
                            cat_id,
                            name,
                        ))
                        .padding([4, 10]),
                    "Open entry",
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
                tooltip(
                    button(text("✕").size(fs.tiny))
                        .on_press(Assembly64BrowserMessage::ToggleFavorite(
                            item_id,
                            cat_id,
                            fav.name.clone(),
                            fav.group.clone(),
                        ))
                        .padding([4, 6])
                        .style(button::text),
                    "Remove from favorites",
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            ]
            .spacing(5)
            .align_y(iced::Alignment::Center)
            .padding([4, 0]);
            items.push(row_w.into());
            items.push(rule::horizontal(1).into());
        }

        let list = scrollable(
            Column::with_children(items)
                .spacing(0)
                .padding(iced::Padding::ZERO.right(12)),
        )
        .height(Length::Fill);

        column![header, rule::horizontal(1), list].spacing(5).into()
    }

    fn view_entry_details(
        &self,
        font_size: u32,
        is_connected: bool,
    ) -> Element<'_, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let entry = match &self.selected_entry {
            Some(e) => e,
            None => {
                return container(text("No entry selected").size(fs.normal))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .into();
            }
        };

        let header = row![
            tooltip(
                button(text("← Back").size(fs.normal))
                    .on_press(Assembly64BrowserMessage::BackToList)
                    .padding([6, 12]),
                "Back to list",
                tooltip::Position::Right,
            )
            .style(container::bordered_box),
            Space::new().width(10),
            text(&entry.name).size(fs.large),
            Space::new().width(Length::Fill),
            text(format!(
                "{} · ID {}",
                self.category_registry.label(entry.category_id),
                entry.item_id
            ))
            .size(fs.small),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        // ── primary info row: group, release date, rating, when added ──
        let mut info: Vec<Element<'_, Assembly64BrowserMessage>> = Vec::new();
        if let Some(g) = &entry.group {
            info.push(text(format!("Group: {}", g)).size(fs.small).into());
        }
        // Prefer the precise `released` date over the bare year — many
        // entries have one or the other but the date is always richer.
        if let Some(released) = &entry.released {
            info.push(
                text(format!("Released: {}", released))
                    .size(fs.small)
                    .into(),
            );
        } else if let Some(y) = entry.year {
            info.push(text(format!("Year: {}", y)).size(fs.small).into());
        }
        if let Some(r) = entry.rating {
            // Show site_rating in parens when it adds precision (e.g.
            // "9 ★★★★★★★★★☆ (9.7)" — averages over multiple votes).
            let detail = match entry.site_rating {
                Some(sr) if (sr - r as f32).abs() >= 0.1 => format!(" ({:.1})", sr),
                _ => String::new(),
            };
            info.push(
                text(format!("Rating: {} {}{}", r, rating_stars(Some(r)), detail))
                    .size(fs.small)
                    .into(),
            );
        } else if let Some(sr) = entry.site_rating {
            info.push(text(format!("Rating: {:.1}", sr)).size(fs.small).into());
        }
        if let Some(u) = &entry.updated {
            // Server returns "yyyy-mm-dd HH:MM:SS.SSSSSS" from /search/meta
            // but just "yyyy-mm-dd" from /search/aql — trim to the date so
            // the row stays compact.
            let date_only = u.split_whitespace().next().unwrap_or(u);
            info.push(text(format!("Added: {}", date_only)).size(fs.small).into());
        }
        if let Some(url) = self.csdb_url(entry) {
            info.push(
                button(text("CSDB →").size(fs.tiny))
                    .on_press(Assembly64BrowserMessage::OpenInBrowser(url))
                    .padding([4, 8])
                    .into(),
            );
        }

        let info_row = row(info).spacing(20);

        // ── secondary row: compo / event / place / sceners ──
        // Only rendered when at least one of these fields is present, so
        // the detail view stays clean for entries that lack scene metadata.
        let mut extras: Vec<Element<'_, Assembly64BrowserMessage>> = Vec::new();
        if let Some(event) = &entry.event {
            let prefix = match entry.place {
                Some(p) => format!("#{} at {}", p, event),
                None => format!("At {}", event),
            };
            extras.push(text(prefix).size(fs.small).into());
        } else if let Some(p) = entry.place {
            extras.push(text(format!("Place #{}", p)).size(fs.small).into());
        }
        if let Some(compo_id) = entry.compo {
            // Only surface the compo-type label when it's known — otherwise
            // a stale `compo 28` placeholder adds noise.
            let label = self.compo_type_registry.label(compo_id);
            if !label.starts_with("compo ") {
                extras.push(
                    text(format!("Compo: {}", label))
                        .size(fs.small)
                        .style(crate::styles::fg(iced::Color::from_rgb(0.7, 0.7, 0.5)))
                        .into(),
                );
            }
        }
        if let Some(handle) = &entry.handle {
            // Sceners are often a long comma-separated list — clip for the
            // header row; a tooltip surfaces the full thing.
            let display = truncate(handle, 60);
            extras.push(
                tooltip(
                    text(format!("Sceners: {}", display))
                        .size(fs.small)
                        .style(crate::styles::fg(iced::Color::from_rgb(0.6, 0.7, 0.85))),
                    text(handle).size(fs.small),
                    tooltip::Position::Bottom,
                )
                .style(container::bordered_box)
                .into(),
            );
        }
        let extras_row: Element<'_, Assembly64BrowserMessage> = if extras.is_empty() {
            Space::new().height(0).into()
        } else {
            row(extras)
                .spacing(20)
                .align_y(iced::Alignment::Center)
                .into()
        };

        let download_all: Element<'_, Assembly64BrowserMessage> = if self.is_loading {
            // A batch is running — offer a cancel instead.
            tooltip(
                button(text("✕ Cancel").size(fs.normal))
                    .on_press(Assembly64BrowserMessage::CancelDownloadAll)
                    .padding([4, 10]),
                text("Stop the batch download (finishes the current file)").size(fs.normal),
                tooltip::Position::Bottom,
            )
            .style(container::bordered_box)
            .into()
        } else if self.entry_files.len() > 1 {
            tooltip(
                button(text("⬇ All").size(fs.normal))
                    .on_press(Assembly64BrowserMessage::DownloadAll)
                    .padding([4, 10]),
                text("Download every file in this entry").size(fs.normal),
                tooltip::Position::Bottom,
            )
            .style(container::bordered_box)
            .into()
        } else {
            Space::new().width(0).into()
        };

        let filter_row = row![
            text("Filter:").size(fs.small),
            pick_list(
                FileFilter::all(),
                Some(self.file_filter),
                Assembly64BrowserMessage::FilterChanged,
            )
            .text_size(fs.normal)
            .width(Length::Fixed(130.0)),
            Space::new().width(20),
            text("Mount to:").size(fs.small),
            pick_list(
                DriveOption::all(),
                Some(self.selected_drive),
                Assembly64BrowserMessage::DriveSelected,
            )
            .text_size(fs.normal)
            .width(Length::Fixed(110.0)),
            Space::new().width(Length::Fill),
            download_all,
            text(format!("{} file(s)", self.entry_files.len())).size(fs.small),
        ]
        .spacing(10)
        .align_y(iced::Alignment::Center);

        let filtered: Vec<&AsmFile> = self
            .entry_files
            .iter()
            .filter(|f| self.file_filter.matches(&f.ext()))
            .collect();

        let mut file_items: Vec<Element<'_, Assembly64BrowserMessage>> = Vec::new();
        if filtered.is_empty() {
            file_items.push(
                container(text("No files match the current filter").size(fs.normal))
                    .padding(20)
                    .into(),
            );
        } else {
            for (idx, file) in filtered.iter().enumerate() {
                file_items.push(self.view_remote_file_row(idx + 1, file, is_connected, font_size));
                file_items.push(rule::horizontal(1).into());
            }
        }

        let file_list = scrollable(
            Column::with_children(file_items)
                .spacing(0)
                .padding(iced::Padding::ZERO.right(12)),
        )
        .height(Length::Fill);

        let content_area: Element<'_, Assembly64BrowserMessage> =
            if let Some(handle) = &self.screenshot_handle {
                let screenshot = container(
                    iced::widget::image(handle.clone())
                        .width(Length::Fixed(384.0))
                        .height(Length::Fixed(272.0))
                        .content_fit(iced::ContentFit::Contain),
                )
                .width(Length::Fixed(390.0))
                .padding(3)
                .style(container::bordered_box);

                row![
                    column![filter_row, rule::horizontal(1), file_list]
                        .spacing(5)
                        .width(Length::Fill)
                        .height(Length::Fill),
                    Space::new().width(5),
                    screenshot,
                ]
                .height(Length::Fill)
                .into()
            } else if self.screenshot_loading {
                let placeholder = container(
                    column![
                        text("🖼").size(fs.icon),
                        text("Loading preview…").size(fs.small),
                    ]
                    .spacing(8)
                    .align_x(iced::Alignment::Center),
                )
                .width(Length::Fixed(390.0))
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill)
                .style(container::bordered_box);
                row![
                    column![filter_row, rule::horizontal(1), file_list]
                        .spacing(5)
                        .width(Length::Fill)
                        .height(Length::Fill),
                    Space::new().width(5),
                    placeholder,
                ]
                .height(Length::Fill)
                .into()
            } else {
                // No screenshot. Assembly64 hosts no preview images, and only
                // CSDB-derived entries can resolve one via the CSDB webservice —
                // other repos (Gamebase64, c64.com, …) simply have none. Show an
                // explicit, informative placeholder so the preview column stays
                // consistent and the user understands *why* there's no image,
                // rather than the panel silently vanishing.
                let note = if self.on_assembly64() && entry.is_csdb_source() {
                    "No screenshot on CSDB for this release"
                } else {
                    "No preview — this source has no images"
                };
                let placeholder = container(
                    column![
                        text("🖼").size(fs.icon),
                        text(note).size(fs.small),
                        text(format!(
                            "Source: {}",
                            self.category_registry.label(entry.category_id)
                        ))
                        .size(fs.tiny)
                        .style(crate::styles::fg(muted_color())),
                    ]
                    .spacing(8)
                    .align_x(iced::Alignment::Center),
                )
                .width(Length::Fixed(390.0))
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill)
                .style(container::bordered_box);
                row![
                    column![filter_row, rule::horizontal(1), file_list]
                        .spacing(5)
                        .width(Length::Fill)
                        .height(Length::Fill),
                    Space::new().width(5),
                    placeholder,
                ]
                .height(Length::Fill)
                .into()
            };

        column![
            header,
            rule::horizontal(1),
            info_row,
            extras_row,
            rule::horizontal(1),
            content_area,
        ]
        .spacing(5)
        .height(Length::Fill)
        .into()
    }

    fn view_remote_file_row<'a>(
        &'a self,
        ordinal: usize,
        file: &'a AsmFile,
        is_connected: bool,
        font_size: u32,
    ) -> Element<'a, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let ext = file.ext();
        let is_selected = self.selected_file_id == Some(file.file_id);
        let is_runnable = crate::file_types::is_runnable(&ext);
        let is_disk_image = crate::file_types::is_disk_image(&ext);
        let is_zip = crate::file_types::is_zip_file(&ext);
        let ext_color = crate::file_types::ext_color(&ext);

        let filename_display = truncate(&file.path, 35);

        let mut row_widget = row![
            text(format!("{:02}.", ordinal))
                .size(fs.tiny)
                .width(Length::Fixed(30.0)),
            tooltip(
                button(text(filename_display).size(fs.normal))
                    .on_press(Assembly64BrowserMessage::SelectFile(file.file_id))
                    .padding([4, 8])
                    .width(Length::Fill)
                    .style(if is_selected {
                        button::primary
                    } else {
                        button::text
                    }),
                text(&file.path).size(fs.normal),
                tooltip::Position::Top,
            )
            .style(container::bordered_box),
            text(ext.to_uppercase())
                .size(fs.tiny)
                .width(Length::Fixed(40.0))
                .style(crate::styles::fg(ext_color)),
            text(file.pretty_size())
                .size(fs.tiny)
                .width(Length::Fixed(80.0))
                .style(crate::styles::fg(iced::Color::from_rgb(0.6, 0.6, 0.6))),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        row_widget = row_widget.push(
            tooltip(
                button(text("↓").size(fs.small))
                    .on_press(Assembly64BrowserMessage::DownloadFile(file.file_id))
                    .padding([4, 8]),
                "Download",
                tooltip::Position::Left,
            )
            .style(container::bordered_box),
        );

        if is_connected {
            row_widget = row_widget.push(
                tooltip(
                    button(text("📤").size(fs.small))
                        .on_press(Assembly64BrowserMessage::SendToDevice(file.file_id))
                        .padding([4, 8]),
                    text("Copy to device storage (Remote pane's current folder)").size(fs.normal),
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        if is_zip {
            row_widget = row_widget.push(
                tooltip(
                    button(text("📦").size(fs.small))
                        .on_press(Assembly64BrowserMessage::ExtractZip(file.file_id))
                        .padding([4, 8]),
                    "Extract ZIP and browse contents",
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        if is_disk_image && is_connected {
            let drive_label = self.selected_drive.device_number();
            row_widget = row_widget.push(
                tooltip(
                    button(text(format!("{}:RO", drive_label)).size(fs.tiny))
                        .on_press(Assembly64BrowserMessage::MountFile(
                            file.file_id,
                            MountMode::ReadOnly,
                        ))
                        .padding([4, 6]),
                    text(format!("Mount Drive {} (Read Only)", drive_label)).size(fs.normal),
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
            row_widget = row_widget.push(
                tooltip(
                    button(text(format!("{}:RW", drive_label)).size(fs.tiny))
                        .on_press(Assembly64BrowserMessage::MountFile(
                            file.file_id,
                            MountMode::ReadWrite,
                        ))
                        .padding([4, 6]),
                    text(format!("Mount Drive {} (Read/Write)", drive_label)).size(fs.normal),
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        if ext == "sid" {
            row_widget = row_widget.push(
                tooltip(
                    button(text("🎵").size(fs.small))
                        .on_press(Assembly64BrowserMessage::PlayInMusicPlayer(file.file_id))
                        .padding([4, 8]),
                    text("Open in Music Player (subsongs + song lengths)").size(fs.normal),
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        if is_runnable && is_connected {
            row_widget = row_widget.push(
                tooltip(
                    button(text("▶").size(fs.small))
                        .on_press(Assembly64BrowserMessage::RunFile(file.file_id))
                        .padding([4, 8]),
                    if is_disk_image {
                        "Mount, reset, and run"
                    } else {
                        "Run on Ultimate64"
                    },
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        row_widget.padding([2, 0]).into()
    }

    fn view_zip_contents(
        &self,
        font_size: u32,
        is_connected: bool,
    ) -> Element<'_, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);

        let extracted = match &self.extracted_zip {
            Some(e) => e,
            None => {
                return container(text("No ZIP extracted").size(fs.normal))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill)
                    .into();
            }
        };

        let header = row![
            tooltip(
                button(text("← Back").size(fs.normal))
                    .on_press(Assembly64BrowserMessage::CloseZipView)
                    .padding([6, 12]),
                "Back to entry",
                tooltip::Position::Right,
            )
            .style(container::bordered_box),
            Space::new().width(10),
            text(format!("📦 {}", extracted.source_filename)).size(fs.large),
            Space::new().width(Length::Fill),
            text(format!("{} file(s)", extracted.files.len())).size(fs.small),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        let drive_row = row![
            text("Mount to:").size(fs.small),
            pick_list(
                DriveOption::all(),
                Some(self.selected_drive),
                Assembly64BrowserMessage::DriveSelected,
            )
            .text_size(fs.normal)
            .width(Length::Fixed(110.0)),
            Space::new().width(Length::Fill),
            text(format!("Extracted to: {}", extracted.extract_dir.display()))
                .size(fs.tiny)
                .style(crate::styles::fg(iced::Color::from_rgb(0.5, 0.5, 0.6))),
        ]
        .spacing(10)
        .align_y(iced::Alignment::Center);

        let mut file_items: Vec<Element<'_, Assembly64BrowserMessage>> = Vec::new();
        if extracted.files.is_empty() {
            file_items.push(
                container(text("No files in archive").size(fs.normal))
                    .padding(20)
                    .into(),
            );
        } else {
            for file in &extracted.files {
                file_items.push(self.view_extracted_file_row(file, is_connected, font_size));
                file_items.push(rule::horizontal(1).into());
            }
        }

        let file_list = scrollable(
            Column::with_children(file_items)
                .spacing(0)
                .padding(iced::Padding::ZERO.right(12)),
        )
        .height(Length::Fill);

        column![
            header,
            rule::horizontal(1),
            drive_row,
            rule::horizontal(1),
            file_list,
        ]
        .spacing(5)
        .into()
    }

    fn view_extracted_file_row<'a>(
        &'a self,
        file: &'a ExtractedFile,
        is_connected: bool,
        font_size: u32,
    ) -> Element<'a, Assembly64BrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let is_selected = self.selected_extracted_file_index == Some(file.index);
        let is_runnable = crate::file_types::is_runnable(&file.ext);
        let is_disk_image = crate::file_types::is_disk_image(&file.ext);
        let ext_color = crate::file_types::ext_color(&file.ext);

        let filename_display = truncate(&file.filename, 40);
        let size_str = if file.size >= 1024 * 1024 {
            format!("{:.1} MB", file.size as f64 / (1024.0 * 1024.0))
        } else if file.size >= 1024 {
            format!("{} KB", file.size / 1024)
        } else {
            format!("{} B", file.size)
        };

        let mut row_widget = row![
            text(format!("{:02}.", file.index))
                .size(fs.tiny)
                .width(Length::Fixed(30.0)),
            tooltip(
                button(text(filename_display).size(fs.normal))
                    .on_press(Assembly64BrowserMessage::SelectExtractedFile(file.index))
                    .padding([4, 8])
                    .width(Length::Fill)
                    .style(if is_selected {
                        button::primary
                    } else {
                        button::text
                    }),
                text(&file.filename).size(fs.normal),
                tooltip::Position::Top,
            )
            .style(container::bordered_box),
            text(file.ext.to_uppercase())
                .size(fs.tiny)
                .width(Length::Fixed(40.0))
                .style(crate::styles::fg(ext_color)),
            text(size_str)
                .size(fs.tiny)
                .width(Length::Fixed(80.0))
                .style(crate::styles::fg(iced::Color::from_rgb(0.6, 0.6, 0.6))),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        if is_disk_image && is_connected {
            let drive_label = self.selected_drive.device_number();
            row_widget = row_widget.push(
                tooltip(
                    button(text(format!("{}:RO", drive_label)).size(fs.tiny))
                        .on_press(Assembly64BrowserMessage::MountExtractedFile(
                            file.index,
                            MountMode::ReadOnly,
                        ))
                        .padding([4, 6]),
                    text(format!("Mount Drive {} (Read Only)", drive_label)).size(fs.normal),
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
            row_widget = row_widget.push(
                tooltip(
                    button(text(format!("{}:RW", drive_label)).size(fs.tiny))
                        .on_press(Assembly64BrowserMessage::MountExtractedFile(
                            file.index,
                            MountMode::ReadWrite,
                        ))
                        .padding([4, 6]),
                    text(format!("Mount Drive {} (Read/Write)", drive_label)).size(fs.normal),
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        if is_connected {
            row_widget = row_widget.push(
                tooltip(
                    button(text("📤").size(fs.small))
                        .on_press(Assembly64BrowserMessage::SendExtractedToDevice(file.index))
                        .padding([4, 8]),
                    text("Copy to device storage (Remote pane's current folder)").size(fs.normal),
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        if file.ext == "sid" {
            row_widget = row_widget.push(
                tooltip(
                    button(text("🎵").size(fs.small))
                        .on_press(Assembly64BrowserMessage::PlayExtractedInMusicPlayer(
                            file.index,
                        ))
                        .padding([4, 8]),
                    text("Open in Music Player (subsongs + song lengths)").size(fs.normal),
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        if is_runnable && is_connected {
            row_widget = row_widget.push(
                tooltip(
                    button(text("▶").size(fs.small))
                        .on_press(Assembly64BrowserMessage::RunExtractedFile(file.index))
                        .padding([4, 8]),
                    if is_disk_image {
                        "Mount, reset, and run"
                    } else {
                        "Run on Ultimate64"
                    },
                    tooltip::Position::Left,
                )
                .style(container::bordered_box),
            );
        }

        row_widget.padding([2, 0]).into()
    }
}

// -----------------------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------------------

/// Overlay `meta` (full record from `/search/meta`) on top of `base` (search-
/// result stub). Server fields win where they're present; the existing fields
/// stay if the server didn't provide them. We preserve `name` from `base`
/// because the search-result name is what the user clicked — keeping it
/// stable avoids a flicker mid-load.
fn merge_entry(base: AsmEntry, meta: AsmEntry) -> AsmEntry {
    AsmEntry {
        item_id: base.item_id,
        category_id: base.category_id,
        name: if base.name.is_empty() {
            meta.name
        } else {
            base.name
        },
        group: meta.group.or(base.group),
        handle: meta.handle.or(base.handle),
        year: meta.year.or(base.year),
        rating: meta.rating.or(base.rating),
        site_rating: meta.site_rating.or(base.site_rating),
        updated: meta.updated.or(base.updated),
        released: meta.released.or(base.released),
        event: meta.event.or(base.event),
        place: meta.place.or(base.place),
        compo: meta.compo.or(base.compo),
        site_category: meta.site_category.or(base.site_category),
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn muted_color() -> iced::Color {
    iced::Color::from_rgb(0.5, 0.5, 0.6)
}

fn source_color(category_id: u16) -> iced::Color {
    if crate::assembly64::is_csdb_category(category_id) {
        iced::Color::from_rgb(0.45, 0.85, 0.55) // CSDB green
    } else if matches!(category_id, 18..=21) {
        iced::Color::from_rgb(0.55, 0.7, 0.95) // HVSC blue
    } else if matches!(category_id, 14 | 15) {
        iced::Color::from_rgb(0.8, 0.65, 0.4) // c64.com amber
    } else if category_id == 33 {
        iced::Color::from_rgb(0.85, 0.55, 0.85) // OneLoad pink
    } else if category_id == 16 {
        iced::Color::from_rgb(0.7, 0.7, 0.95) // Gamebase64
    } else {
        iced::Color::from_rgb(0.7, 0.7, 0.75)
    }
}

fn sanitize_dirname(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = s.trim().to_string();
    if trimmed.is_empty() {
        "Other".to_string()
    } else {
        trimmed
    }
}

fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c == '/' || c == '\\' || c < ' ' {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Download one Assembly64 file and write it into `out_dir`, returning the saved
/// path. Shared by the plain download, the Music Player handoff, and batch
/// download so the network + write logic lives in one place.
async fn download_to_disk(
    cfg: ClientCfg,
    entry: AsmEntry,
    file: AsmFile,
    out_dir: PathBuf,
) -> Result<PathBuf, String> {
    let client = cfg.build().map_err(|e| e.to_string())?;
    let bytes = tokio::time::timeout(
        tokio::time::Duration::from_secs(DOWNLOAD_TIMEOUT_SECS),
        client.download(&entry.item_id, entry.category_id, file.file_id),
    )
    .await
    .map_err(|_| "Download timed out".to_string())?
    .map_err(|e| e.to_string())?;
    tokio::fs::create_dir_all(&out_dir)
        .await
        .map_err(|e| e.to_string())?;
    let safe_name = sanitize_filename(&file.path);
    let out_path = out_dir.join(&safe_name);
    tokio::fs::write(&out_path, &bytes)
        .await
        .map_err(|e| e.to_string())?;
    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_caps_long_strings() {
        let s = truncate("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 5);
        assert_eq!(s.chars().count(), 5);
        assert!(s.ends_with('…'));
    }

    #[test]
    fn truncate_passes_short_strings() {
        assert_eq!(truncate("ok", 10), "ok");
    }

    #[test]
    fn sanitize_dirname_replaces_special_chars() {
        assert_eq!(sanitize_dirname("CSDB Demos / Misc"), "CSDB Demos _ Misc");
        assert_eq!(sanitize_dirname(""), "Other");
    }

    #[test]
    fn sanitize_filename_strips_path_separators() {
        assert_eq!(sanitize_filename("a/b/c.d64"), "a_b_c.d64");
    }
}

impl crate::tab::TabController for Assembly64Browser {
    type Message = Assembly64BrowserMessage;
    fn update(
        &mut self,
        message: Assembly64BrowserMessage,
        ctx: crate::tab::TabContext,
    ) -> iced::Task<Assembly64BrowserMessage> {
        self.update_impl(message, ctx.connection, ctx.host, ctx.password)
    }
}
