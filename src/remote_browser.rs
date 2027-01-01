use crate::remote_device::RemoteDevice;
use iced::{
    widget::{
        button, checkbox, column, container, pick_list, progress_bar, row, rule, scrollable, text,
        text_input, tooltip, Column, Space,
    },
    Element, Length, Subscription, Task,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use crate::api;
use crate::dir_preview::ContentPreview;
use crate::disk_image::{DiskInfo, FileType};
use crate::file_browser::DriveOption;
use crate::ftp_ops::*;

#[derive(Debug, Clone)]
pub enum RemoteBrowserMessage {
    RefreshFiles,
    FilesLoaded(Result<Vec<RemoteFileEntry>, String>),
    FileSelected(String),
    NavigateUp,
    NavigateToPath(String),
    DownloadFile(String),
    DownloadComplete(Result<(String, Vec<u8>), String>),
    UploadFile(PathBuf, String), // local path, remote destination
    /// Upload into a directory that should be created if missing (local path,
    /// remote directory). Used by the Assembly64 "send to device" flow to
    /// recreate the `Assembly64/<Category>/` layout on the device.
    UploadFileToDir(PathBuf, String),
    UploadComplete(Result<String, String>),
    UploadDirectory(PathBuf, String), // local directory path, remote destination
    UploadDirectoryComplete(Result<String, String>),
    // Runners - execute files on Ultimate64
    RunPrg(String),
    LoadPrg(String),
    RunCrt(String),
    PlaySid(String),
    PlayMod(String),
    RunnerComplete(Result<String, String>),
    // Disk mounting
    MountDisk(String, String, String), // path, drive (a/b), mode (readwrite/readonly/unlinked)
    MountComplete(Result<String, String>),
    RunDisk(String, String), // path, drive - mount and reset
    // Selection (checkboxes)
    ToggleFileCheck(String, bool),
    SelectAll,
    SelectNone,
    // Batch download
    DownloadCheckedToLocal(PathBuf), // local destination directory
    DownloadBatchComplete(Result<String, String>),
    // Filter
    FilterChanged(String),
    // Disk info popup
    ShowDiskInfo(String),
    DiskInfoLoaded(Result<DiskInfo, String>),

    // Disk image creator
    ShowCreateDisk,
    CloseCreateDisk,
    CreateDiskNameChanged(String),
    CreateDiskIdChanged(String),
    CreateDiskTypeChanged(DiskCreateType),
    CreateDiskTracksChanged(String),
    CreateDiskConfirm,
    CreateDiskComplete(Result<String, String>),
    CloseDiskInfo,
    // Content preview popup (text/image files)
    ShowContentPreview(String),
    ContentPreviewLoaded(Result<ContentPreview, String>),
    CloseContentPreview,
    /// Game Mode launcher messages — delegated to [`crate::game_mode::GameMode`].
    Game(crate::game_mode::GameModeMessage),
    // Transfer progress (polled by subscription)
    ProgressTick,

    // ── Delete ────────────────────────────────────────────────────────────────
    /// Request deletion of a single file/dir (shows confirm dialog)
    DeleteFile(String),
    /// Request deletion of all currently checked files/dirs (shows confirm dialog)
    DeleteChecked,
    /// User confirmed the pending deletion — execute it
    DeleteConfirm,
    /// User cancelled the pending deletion
    DeleteCancel,
    /// Async deletion finished
    DeleteComplete(Result<String, String>),

    // ── Rename ───────────────────────────────────────────────────────────────
    /// Open the rename dialog for a given remote path
    RenameFile(String),
    /// User is typing the new name
    RenameInputChanged(String),
    /// User confirmed the rename — execute it
    RenameConfirm,
    /// User cancelled the rename
    RenameCancel,
    /// Async rename finished
    RenameComplete(Result<String, String>),

    // ── Create Directory ──────────────────────────────────────────────────
    /// Show the create directory dialog
    ShowCreateDir,
    /// User is typing the directory name
    CreateDirNameChanged(String),
    /// User confirmed — create the directory
    CreateDirConfirm,
    /// User cancelled
    CreateDirCancel,
    /// Async mkdir finished
    CreateDirComplete(Result<String, String>),

    /// Register the current device folder as a Game Mode library root. Handled
    /// by the app (which owns Settings); the browser just signals the request.
    AddAsGameLibrary,

    // ── Favorites ────────────────────────────────────────────────────────
    /// Toggle the *current* path in/out of favorites (toolbar star).
    ToggleCurrentFavorite,
    /// Toggle an arbitrary device path — fired from the inline context
    /// menu's explicit ★/☆ button. Auto-closes the context menu.
    ToggleFavorite(String),
    /// Navigate to a favorite chosen from the toolbar dropdown.
    NavigateToFavorite(String),
    /// Right-click on a folder row — opens the inline context menu.
    OpenContextMenu(String),
    /// Load a ROM already on the device into a drive. (device path, "a"|"b")
    LoadDriveRom(String, String),
    /// Result of a drive-ROM load.
    LoadDriveRomComplete(Result<String, String>),
    /// Click on the context menu's Cancel button.
    CloseContextMenu,
    /// User typed in the editable path field — buffer update only.
    PathInputChanged(String),
    /// User pressed Enter in the editable path field — navigate to it.
    PathInputSubmit,

    // ── Sort ─────────────────────────────────────────────────────────────
    /// Change sort column (or toggle order if same column)
    SortBy(crate::file_types::SortColumn),

    /// Drive picker changed
    DriveSelected(DriveOption),
}

/// State for the delete confirmation dialog
#[derive(Debug, Clone)]
struct DeletePending {
    /// All paths that will be deleted (files and/or directories)
    paths: Vec<String>,
    /// Human-readable summary shown in the dialog
    summary: String,
}

/// State for the rename dialog
#[derive(Debug, Clone)]
struct RenamePending {
    /// Full remote path of the item being renamed
    original_path: String,
    /// Current value of the name text input
    new_name: String,
}

#[derive(Debug, Clone)]
pub struct RemoteBrowser {
    pub current_path: String,
    pub files: Vec<RemoteFileEntry>,
    pub selected_file: Option<String>,
    pub status_message: Option<String>,
    pub is_loading: bool,
    pub is_connected: bool,
    pub host_address: Option<String>,
    /// Firmware the device reports, for the 3.15 feature gate.
    pub device_caps: crate::device_caps::DeviceCaps,
    pub password: Option<String>,
    pub filter: String,
    // Checked files for batch operations
    pub checked_files: HashSet<String>,
    // Disk info popup state
    disk_info_popup: Option<DiskInfo>,
    disk_info_path: Option<String>,
    disk_info_loading: bool,
    // Rendered C64-style PETSCII listing image (PNG bytes)
    disk_listing_image: Option<Vec<u8>>,
    // Disk image creator dialog state
    show_create_disk: bool,
    create_disk_name: String,
    create_disk_id: String,
    create_disk_type: DiskCreateType,
    /// Track count for the DNP format, as typed. Kept as text so a half-typed
    /// number does not snap back under the cursor.
    create_disk_tracks: String,
    create_disk_busy: bool,

    // Content preview popup state (text/image files)
    content_preview: Option<ContentPreview>,
    content_preview_path: Option<String>,
    content_preview_loading: bool,
    // Transfer progress (shared with async FTP tasks)
    transfer_progress: Arc<std::sync::Mutex<Option<TransferProgress>>>,

    // Delete confirm dialog
    delete_pending: Option<DeletePending>,
    // Rename dialog
    rename_pending: Option<RenamePending>,
    // Create directory dialog
    show_create_dir: bool,
    create_dir_name: String,
    // Sort state
    sort_column: crate::file_types::SortColumn,
    sort_order: crate::file_types::SortOrder,
    // Drive selector
    pub selected_drive: DriveOption,
    // Cached root directory names for quick nav
    root_dirs: Vec<String>,
    /// Persisted favorite folders on the device. Star button toggles the
    /// current path; the dropdown navigates to a saved one; right-click on
    /// a folder row opens a context menu over that folder.
    favorites: Vec<String>,
    /// When set, the file list renders an inline action bar (★ toggle +
    /// Cancel) under the row whose path matches.
    context_menu_for: Option<String>,
    /// Path we just tried to open via the favorites dropdown. If the
    /// resulting `FilesLoaded` is an Err, that favorite is auto-removed —
    /// keeps the dropdown from filling up with broken entries.
    pending_favorite_check: Option<String>,
    /// Editable path field shown at the top of the pane. Synced to
    /// `current_path` after each navigation; user can type a path and
    /// press Enter to jump there.
    path_input: String,

    /// Game Mode launcher — self-contained in [`crate::game_mode`].
    pub game: crate::game_mode::GameMode,
}

const FAVORITES_FILE: &str = "remote_favorites.json";
/// Stable widget id for the editable remote path field — used by the
/// app-level Ctrl+L keybind in main.rs to focus this input from anywhere.
pub const PATH_INPUT_ID: &str = "remote_path_input";

impl Default for RemoteBrowser {
    fn default() -> Self {
        Self {
            current_path: "/".to_string(),
            files: Vec::new(),
            selected_file: None,
            status_message: Some("Not connected".to_string()),
            is_loading: false,
            is_connected: false,
            host_address: None,
            device_caps: crate::device_caps::DeviceCaps::default(),
            password: None,
            filter: String::new(),
            checked_files: HashSet::new(),
            disk_info_popup: None,
            disk_info_path: None,
            show_create_disk: false,
            create_disk_name: "NEWDISK".to_string(),
            create_disk_id: "01 2A".to_string(),
            create_disk_type: DiskCreateType::D64,
            create_disk_tracks: crate::ftp_ops::DNP_TRACKS_DEFAULT.to_string(),
            create_disk_busy: false,
            disk_info_loading: false,
            disk_listing_image: None,
            content_preview: None,
            content_preview_path: None,
            content_preview_loading: false,
            transfer_progress: Arc::new(std::sync::Mutex::new(None)),
            delete_pending: None,
            rename_pending: None,
            show_create_dir: false,
            create_dir_name: String::new(),
            sort_column: crate::file_types::SortColumn::Name,
            sort_order: crate::file_types::SortOrder::Ascending,
            selected_drive: DriveOption::A,
            root_dirs: Vec::new(),
            favorites: crate::folder_favorites::load(FAVORITES_FILE),
            context_menu_for: None,
            pending_favorite_check: None,
            path_input: "/".to_string(),
            game: crate::game_mode::GameMode::new(),
        }
    }
}

impl RemoteBrowser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record what the connected device supports. Resolved capabilities, not
    /// a version string — see [`crate::device_caps`] for why the number alone
    /// cannot gate.
    pub fn set_device_caps(&mut self, caps: crate::device_caps::DeviceCaps) {
        self.device_caps = caps;
    }

    /// Test shorthand for a device whose version alone decides the matter.
    #[cfg(test)]
    pub fn set_device_firmware(&mut self, firmware: Option<String>) {
        self.set_device_caps(crate::device_caps::DeviceCaps::from_firmware(
            firmware.as_deref(),
        ));
    }

    /// Whether the device can format disk images itself.
    pub fn supports_native_disk_create(&self) -> bool {
        self.device_caps.has_315_api()
    }

    pub fn set_host(&mut self, host: Option<String>, password: Option<String>) {
        self.host_address = host.map(|h| {
            h.trim_start_matches("http://")
                .trim_start_matches("https://")
                .to_string()
        });
        self.password = password;
        self.is_connected = self.host_address.is_some();
        if self.host_address.is_none() {
            self.files.clear();
            self.status_message = Some("Not connected".to_string());
        }
    }

    /// Launch a game that lives on the local filesystem: read its bytes and
    /// upload+run them on the device (`.prg`/`.crt`/`.sid`), or upload+mount+
    /// autoload for a disk image. Device-resident games use the path-based run
    /// handlers instead.
    fn launch_local_game(
        &mut self,
        path: String,
        ext: &str,
        connection: Option<Arc<Mutex<dyn RemoteDevice>>>,
    ) -> Task<RemoteBrowserMessage> {
        let Some(host_ip) = self.host_address.clone() else {
            self.status_message = Some("Not connected".to_string());
            return Task::none();
        };
        let host = format!("http://{}", host_ip);
        let password = self.password.clone();

        if crate::file_types::is_disk_image(ext) {
            let disk = std::path::PathBuf::from(path);
            // Pass the raw device IP (from config) — run_local_disk_async uses it
            // for the port-64 socket and builds the REST URL itself.
            return Task::perform(
                async move {
                    api::run_local_disk_async(&host_ip, &disk, "a", password.as_deref(), connection)
                        .await
                },
                RemoteBrowserMessage::MountComplete,
            );
        }

        let runner = match ext {
            "crt" => "run_crt",
            "sid" => "sidplay",
            _ => "run_prg", // prg/p00/… and anything else runnable
        }
        .to_string();
        Task::perform(
            async move {
                let bytes = tokio::fs::read(&path)
                    .await
                    .map_err(|e| format!("Read failed: {}", e))?;
                api::upload_runner_async(&host, &runner, bytes, password.as_deref())
                    .await
                    .map(|_| format!("Launched {}", path.rsplit('/').next().unwrap_or("game")))
            },
            RemoteBrowserMessage::RunnerComplete,
        )
    }

    pub fn update_impl(
        &mut self,
        message: RemoteBrowserMessage,
        _connection: Option<Arc<Mutex<dyn RemoteDevice>>>,
    ) -> Task<RemoteBrowserMessage> {
        match message {
            RemoteBrowserMessage::RefreshFiles => {
                if let Some(host) = &self.host_address {
                    self.is_loading = true;
                    self.status_message = Some("Loading...".to_string());
                    let path = self.current_path.clone();
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        fetch_files_ftp(host, path, password),
                        RemoteBrowserMessage::FilesLoaded,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    self.is_connected = false;
                    Task::none()
                }
            }

            RemoteBrowserMessage::FilesLoaded(result) => {
                self.is_loading = false;
                match result {
                    Ok(files) => {
                        // Cache root directories for the quick nav bar
                        if self.current_path == "/" {
                            self.root_dirs = files
                                .iter()
                                .filter(|f| f.is_dir)
                                .map(|f| f.name.clone())
                                .collect();
                        }
                        self.files = files;
                        self.sort_files();
                        self.is_connected = true;
                        self.status_message = Some(format!("{} items", self.files.len()));
                        // Successful navigation means the favorite is fine.
                        self.pending_favorite_check = None;
                        // Keep the editable path field in sync with the
                        // newly-loaded directory.
                        self.path_input = self.current_path.clone();
                    }
                    Err(e) => {
                        // If the failed listing was a favorite the user just
                        // picked, treat it as "stale" and remove from the
                        // dropdown — keeps the list useful over time. Note
                        // that transient device-offline errors will also
                        // remove favorites; that's a known trade-off the
                        // user can re-add the entry from the new path.
                        if let Some(stale) = self.pending_favorite_check.take() {
                            if stale == self.current_path {
                                let label = remote_basename(&stale);
                                self.favorites.retain(|p| *p != stale);
                                self.persist_favorites();
                                self.status_message = Some(format!(
                                    "Removed missing favorite: {} ({}) — {}",
                                    label, stale, e
                                ));
                                return Task::none();
                            }
                        }
                        self.status_message = Some(format!("{}", e));
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::FileSelected(path) => {
                if let Some(entry) = self.files.iter().find(|f| f.path == path) {
                    if entry.is_dir {
                        self.current_path = path;
                        self.selected_file = None;
                        self.checked_files.clear();
                        return self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection);
                    } else {
                        self.selected_file = Some(path);
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::NavigateUp => {
                if self.current_path != "/" {
                    self.checked_files.clear();
                    if let Some(parent) = PathBuf::from(&self.current_path).parent() {
                        self.current_path = parent.to_string_lossy().to_string();
                        if self.current_path.is_empty() {
                            self.current_path = "/".to_string();
                        }
                    }
                    return self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection);
                }
                Task::none()
            }

            RemoteBrowserMessage::NavigateToPath(path) => {
                self.current_path = path;
                self.checked_files.clear();
                self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection)
            }

            RemoteBrowserMessage::DownloadFile(remote_path) => {
                if let Some(host) = &self.host_address {
                    let filename = remote_path.rsplit('/').next().unwrap_or("file").to_string();
                    self.status_message = Some(format!("Downloading {}...", filename));
                    if let Ok(mut g) = self.transfer_progress.lock() {
                        *g = Some(TransferProgress {
                            current: 0,
                            total: 1,
                            current_file: filename,
                            operation: "Downloading".to_string(),
                            done: false,
                            cancelled: false,
                            started_at: std::time::Instant::now(),
                            bytes_transferred: 0,
                            bytes_total: 0,
                        });
                    }
                    let host = host.clone();
                    let password = self.password.clone();
                    let progress = self.transfer_progress.clone();
                    Task::perform(
                        download_file_ftp_with_progress(host, remote_path, password, progress),
                        RemoteBrowserMessage::DownloadComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::DownloadComplete(result) => {
                if let Ok(mut g) = self.transfer_progress.lock() {
                    *g = None;
                }
                match result {
                    Ok((name, _data)) => {
                        self.status_message = Some(format!("Downloaded: {}", name));
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Download failed: {}", e));
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::UploadFile(local_path, remote_dest) => {
                if let Some(host) = &self.host_address {
                    let filename = local_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_string();
                    self.status_message = Some(format!("Uploading {}...", filename));
                    if let Ok(mut g) = self.transfer_progress.lock() {
                        *g = Some(TransferProgress {
                            current: 0,
                            total: 1,
                            current_file: filename,
                            operation: "Uploading".to_string(),
                            done: false,
                            cancelled: false,
                            started_at: std::time::Instant::now(),
                            bytes_transferred: 0,
                            bytes_total: 0,
                        });
                    }
                    let host = host.clone();
                    let password = self.password.clone();
                    let progress = self.transfer_progress.clone();
                    Task::perform(
                        upload_file_ftp(host, local_path, remote_dest, password, progress),
                        RemoteBrowserMessage::UploadComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::UploadFileToDir(local_path, remote_dir) => {
                if let Some(host) = &self.host_address {
                    let filename = local_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_string();
                    self.status_message = Some(format!("Uploading {} → {}…", filename, remote_dir));
                    if let Ok(mut g) = self.transfer_progress.lock() {
                        *g = Some(TransferProgress {
                            current: 0,
                            total: 1,
                            current_file: filename,
                            operation: "Uploading".to_string(),
                            done: false,
                            cancelled: false,
                            started_at: std::time::Instant::now(),
                            bytes_transferred: 0,
                            bytes_total: 0,
                        });
                    }
                    let host = host.clone();
                    let password = self.password.clone();
                    let progress = self.transfer_progress.clone();
                    Task::perform(
                        crate::ftp_ops::upload_file_ftp_to_dir(
                            host, local_path, remote_dir, password, progress,
                        ),
                        RemoteBrowserMessage::UploadComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::UploadComplete(result) => {
                if let Ok(mut g) = self.transfer_progress.lock() {
                    *g = None;
                }
                match result {
                    Ok(name) => {
                        self.status_message = Some(format!("Uploaded: {}", name));
                        return self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection);
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Upload failed: {}", e));
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::UploadDirectory(local_path, remote_dest) => {
                if let Some(host) = &self.host_address {
                    self.status_message = Some("Uploading directory...".to_string());
                    let host = host.clone();
                    let password = self.password.clone();
                    let progress = self.transfer_progress.clone();
                    Task::perform(
                        upload_directory_ftp(host, local_path, remote_dest, password, progress),
                        RemoteBrowserMessage::UploadDirectoryComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::UploadDirectoryComplete(result) => {
                if let Ok(mut g) = self.transfer_progress.lock() {
                    *g = None;
                }
                match result {
                    Ok(msg) => {
                        self.status_message = Some(msg);
                        return self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection);
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Directory upload failed: {}", e));
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::RunPrg(path) => {
                if let Some(host) = &self.host_address {
                    self.status_message = Some("Running PRG...".to_string());
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        async move { api::run_prg(&host, &path, password).await },
                        RemoteBrowserMessage::RunnerComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::LoadPrg(path) => {
                if let Some(host) = &self.host_address {
                    self.status_message = Some("Loading PRG...".to_string());
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        async move { api::load_prg_async(&host, &path, password.as_deref()).await },
                        RemoteBrowserMessage::RunnerComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::RunCrt(path) => {
                if let Some(host) = &self.host_address {
                    self.status_message = Some("Running CRT...".to_string());
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        async move { api::run_crt(&host, &path, password).await },
                        RemoteBrowserMessage::RunnerComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::PlaySid(path) => {
                if let Some(host) = &self.host_address {
                    self.status_message = Some("Playing SID...".to_string());
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        async move { api::sidplay(&host, &path, password).await },
                        RemoteBrowserMessage::RunnerComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::PlayMod(path) => {
                if let Some(host) = &self.host_address {
                    self.status_message = Some("Playing MOD...".to_string());
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        async move { api::modplay(&host, &path, password).await },
                        RemoteBrowserMessage::RunnerComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::RunnerComplete(result) => {
                match result {
                    Ok(msg) => self.status_message = Some(msg),
                    Err(e) => self.status_message = Some(format!("Failed: {}", e)),
                }
                Task::none()
            }

            RemoteBrowserMessage::MountDisk(path, drive, mode) => {
                if let Some(host) = &self.host_address {
                    self.status_message =
                        Some(format!("Mounting to drive {}...", drive.to_uppercase()));
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        async move { api::mount_disk(&host, &path, &drive, &mode, password).await },
                        RemoteBrowserMessage::MountComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::MountComplete(result) => {
                match result {
                    Ok(msg) => self.status_message = Some(msg),
                    Err(e) => self.status_message = Some(format!("Mount failed: {}", e)),
                }
                Task::none()
            }

            RemoteBrowserMessage::RunDisk(path, drive) => {
                if let Some(host) = &self.host_address {
                    self.status_message =
                        Some(format!("Running disk on drive {}...", drive.to_uppercase()));
                    let host = host.clone();
                    let password = self.password.clone();
                    let conn = _connection.clone();
                    Task::perform(
                        async move { api::run_disk(&host, &path, &drive, password, conn).await },
                        RemoteBrowserMessage::MountComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::ToggleFileCheck(path, checked) => {
                if checked {
                    self.checked_files.insert(path);
                } else {
                    self.checked_files.remove(&path);
                }
                Task::none()
            }

            RemoteBrowserMessage::SelectAll => {
                for file in &self.files {
                    self.checked_files.insert(file.path.clone());
                }
                Task::none()
            }

            RemoteBrowserMessage::SelectNone => {
                self.checked_files.clear();
                Task::none()
            }

            RemoteBrowserMessage::DownloadCheckedToLocal(local_dest) => {
                if self.checked_files.is_empty() {
                    self.status_message = Some("No files selected".to_string());
                    return Task::none();
                }
                if let Some(host) = &self.host_address {
                    let checked: Vec<String> = self.checked_files.iter().cloned().collect();
                    let mut file_paths = Vec::new();
                    let mut dir_paths = Vec::new();
                    for path in &checked {
                        if let Some(entry) = self.files.iter().find(|f| &f.path == path) {
                            if entry.is_dir {
                                dir_paths.push(path.clone());
                            } else {
                                file_paths.push(path.clone());
                            }
                        }
                    }
                    let total = file_paths.len() + dir_paths.len();
                    self.status_message = Some(format!("Downloading {} item(s)...", total));
                    let host = host.clone();
                    let password = self.password.clone();
                    let progress = self.transfer_progress.clone();
                    Task::perform(
                        download_batch_ftp(
                            host, file_paths, dir_paths, local_dest, password, progress,
                        ),
                        RemoteBrowserMessage::DownloadBatchComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::DownloadBatchComplete(result) => {
                if let Ok(mut g) = self.transfer_progress.lock() {
                    *g = None;
                }
                match result {
                    Ok(msg) => {
                        self.status_message = Some(msg);
                        self.checked_files.clear();
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Download failed: {}", e));
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::FilterChanged(value) => {
                self.filter = value;
                Task::none()
            }

            RemoteBrowserMessage::ShowDiskInfo(path) => {
                if let Some(host) = &self.host_address {
                    self.disk_info_loading = true;
                    self.disk_info_path = Some(path.clone());
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        load_remote_disk_info(host, path, password),
                        RemoteBrowserMessage::DiskInfoLoaded,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::DiskInfoLoaded(result) => {
                self.disk_info_loading = false;
                match result {
                    Ok(info) => {
                        self.disk_listing_image =
                            Some(crate::dir_preview::render_disk_listing_image(&info));
                        self.disk_info_popup = Some(info);
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Failed to read disk: {}", e));
                        self.disk_info_path = None;
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::ShowCreateDisk => {
                self.show_create_disk = true;
                Task::none()
            }
            RemoteBrowserMessage::CloseCreateDisk => {
                self.show_create_disk = false;
                self.create_disk_busy = false;
                Task::none()
            }
            RemoteBrowserMessage::CreateDiskNameChanged(s) => {
                self.create_disk_name = s.to_uppercase().chars().take(16).collect();
                Task::none()
            }
            RemoteBrowserMessage::CreateDiskIdChanged(s) => {
                self.create_disk_id = s.to_uppercase().chars().take(5).collect();
                Task::none()
            }
            RemoteBrowserMessage::CreateDiskTypeChanged(t) => {
                self.create_disk_type = t;
                Task::none()
            }
            RemoteBrowserMessage::CreateDiskTracksChanged(s) => {
                // Digits only, and never more than three — the range tops out
                // at 255, so a fourth digit can only ever be a typo.
                self.create_disk_tracks =
                    s.chars().filter(|c| c.is_ascii_digit()).take(3).collect();
                Task::none()
            }
            RemoteBrowserMessage::CreateDiskConfirm => {
                if let Some(host) = self.host_address.clone() {
                    let disk_type = self.create_disk_type;
                    // Firmware 3.15 formats the image on the device from one
                    // call; older firmware needs the build-locally-then-upload
                    // path below.
                    let native = self.supports_native_disk_create();

                    // Two of the formats exist only as a device create call.
                    // The dialog hides them without it, so this is the belt to
                    // that brace — and it explains itself rather than falling
                    // through to a builder that cannot honour the request.
                    if disk_type.needs_device_format() && !native {
                        self.status_message = Some(format!(
                            "{} images need firmware 3.15 or newer on the device",
                            disk_type.short_label()
                        ));
                        return Task::none();
                    }

                    // DNP is sized by its track count and the firmware has no
                    // default for it, so a bad entry stops here.
                    let tracks = if disk_type.takes_track_count() {
                        match crate::ftp_ops::parse_dnp_tracks(&self.create_disk_tracks) {
                            Ok(t) => t,
                            Err(e) => {
                                self.status_message = Some(e);
                                return Task::none();
                            }
                        }
                    } else {
                        crate::ftp_ops::DNP_TRACKS_DEFAULT
                    };

                    self.create_disk_busy = true;
                    let name = self.create_disk_name.clone();
                    let id = self.create_disk_id.clone();
                    let dest = self.current_path.clone();
                    let password = self.password.clone();
                    Task::perform(
                        async move {
                            if native {
                                return create_disk_native(
                                    &host,
                                    &name,
                                    &id,
                                    disk_type,
                                    tracks,
                                    &dest,
                                    password.as_deref(),
                                )
                                .await;
                            }
                            // 60s hard cap — the inner work is "build a few KB
                            // disk image then FTP-upload it". On a healthy
                            // device this finishes in well under a second;
                            // the cap protects against a hung FTP layer
                            // pinning the worker thread.
                            match tokio::time::timeout(
                                std::time::Duration::from_secs(60),
                                tokio::task::spawn_blocking(move || {
                                    create_and_upload_disk(
                                        host, name, id, disk_type, dest, password,
                                    )
                                }),
                            )
                            .await
                            {
                                Ok(Ok(inner)) => inner,
                                Ok(Err(e)) => Err(e.to_string()),
                                Err(_) => {
                                    Err("Disk creation timed out after 60s — device may be offline"
                                        .to_string())
                                }
                            }
                        },
                        RemoteBrowserMessage::CreateDiskComplete,
                    )
                } else {
                    Task::none()
                }
            }
            RemoteBrowserMessage::CreateDiskComplete(result) => {
                self.create_disk_busy = false;
                self.show_create_disk = false;
                match result {
                    Ok(name) => {
                        self.status_message = Some(format!("Created: {}", name));
                        if let Some(host) = self.host_address.clone() {
                            let path = self.current_path.clone();
                            let password = self.password.clone();
                            self.is_loading = true;
                            return Task::perform(
                                fetch_files_ftp(host, path, password),
                                RemoteBrowserMessage::FilesLoaded,
                            );
                        }
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Create failed: {}", e));
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::CloseDiskInfo => {
                self.disk_info_popup = None;
                self.disk_info_path = None;
                self.disk_listing_image = None;
                Task::none()
            }

            RemoteBrowserMessage::ShowContentPreview(path) => {
                if let Some(host) = &self.host_address {
                    self.content_preview_loading = true;
                    let filename = path.rsplit('/').next().unwrap_or("file");
                    self.status_message = Some(format!("Downloading {}...", filename));
                    self.content_preview_path = Some(path.clone());
                    let host = host.clone();
                    let password = self.password.clone();
                    Task::perform(
                        load_remote_content_preview(host, path, password),
                        RemoteBrowserMessage::ContentPreviewLoaded,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::ContentPreviewLoaded(result) => {
                self.content_preview_loading = false;
                match result {
                    Ok(preview) => self.content_preview = Some(preview),
                    Err(e) => {
                        self.status_message = Some(format!("Failed to load content: {}", e));
                        self.content_preview_path = None;
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::CloseContentPreview => {
                self.content_preview = None;
                self.content_preview_path = None;
                Task::none()
            }

            // Game Mode is self-contained: forward to the module, then turn a
            // requested launch into a run/mount action.
            RemoteBrowserMessage::Game(msg) => {
                let ctx = crate::game_mode::GameCtx {
                    host: self.host_address.clone(),
                    password: self.password.clone(),
                };
                let up = self.game.update(msg, ctx);
                let task = up.task.map(RemoteBrowserMessage::Game);
                let Some(launch) = up.launch else {
                    return task;
                };
                self.status_message = Some(format!("Launching {}…", remote_basename(&launch.path)));
                let ext = launch.path.rsplit('.').next().unwrap_or("").to_lowercase();
                if launch.local {
                    // Local game: upload its bytes to the device and run.
                    let run = self.launch_local_game(launch.path, &ext, _connection);
                    Task::batch([task, run])
                } else {
                    // Device game: run from the device filesystem by path.
                    let run = if ext == "crt" {
                        RemoteBrowserMessage::RunCrt(launch.path)
                    } else if crate::file_types::is_disk_image(&ext) {
                        RemoteBrowserMessage::RunDisk(launch.path, "a".to_string())
                    } else {
                        RemoteBrowserMessage::RunPrg(launch.path)
                    };
                    Task::batch([task, self.update_impl(run, _connection)])
                }
            }

            RemoteBrowserMessage::ProgressTick => {
                if let Ok(guard) = self.transfer_progress.lock() {
                    if let Some(ref progress) = *guard {
                        if progress.done {
                            drop(guard);
                            if let Ok(mut g) = self.transfer_progress.lock() {
                                *g = None;
                            }
                        } else {
                            self.status_message = Some(format!(
                                "{} ({}/{}) {}",
                                progress.operation,
                                progress.current,
                                progress.total,
                                progress.current_file
                            ));
                        }
                    }
                }
                Task::none()
            }

            // ── Delete ────────────────────────────────────────────────────────
            RemoteBrowserMessage::DeleteFile(path) => {
                // Single file/dir delete — show confirmation dialog
                let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                let is_dir = self
                    .files
                    .iter()
                    .find(|f| f.path == path)
                    .map(|f| f.is_dir)
                    .unwrap_or(false);
                let summary = if is_dir {
                    format!("Delete directory \"{}\" and ALL its contents?", name)
                } else {
                    format!("Delete file \"{}\"?", name)
                };
                self.delete_pending = Some(DeletePending {
                    paths: vec![path],
                    summary,
                });
                Task::none()
            }

            RemoteBrowserMessage::DeleteChecked => {
                if self.checked_files.is_empty() {
                    self.status_message = Some("No files selected".to_string());
                    return Task::none();
                }
                let paths: Vec<String> = self.checked_files.iter().cloned().collect();
                let file_count = paths
                    .iter()
                    .filter(|p| {
                        self.files
                            .iter()
                            .find(|f| &f.path == *p)
                            .map(|f| !f.is_dir)
                            .unwrap_or(true)
                    })
                    .count();
                let dir_count = paths.len() - file_count;

                let summary = match (file_count, dir_count) {
                    (f, 0) => format!("Delete {} file(s)?", f),
                    (0, d) => format!(
                        "Delete {} director{}? (recursive)",
                        d,
                        if d == 1 { "y" } else { "ies" }
                    ),
                    (f, d) => format!(
                        "Delete {} file(s) and {} director{}? (recursive)",
                        f,
                        d,
                        if d == 1 { "y" } else { "ies" }
                    ),
                };
                self.delete_pending = Some(DeletePending { paths, summary });
                Task::none()
            }

            RemoteBrowserMessage::DeleteCancel => {
                self.delete_pending = None;
                Task::none()
            }

            RemoteBrowserMessage::DeleteConfirm => {
                let pending = match self.delete_pending.take() {
                    Some(p) => p,
                    None => return Task::none(),
                };
                if let Some(host) = &self.host_address {
                    let count = pending.paths.len();
                    self.status_message = Some(format!("Deleting {} item(s)...", count));
                    if let Ok(mut g) = self.transfer_progress.lock() {
                        *g = Some(TransferProgress {
                            current: 0,
                            total: count,
                            current_file: String::new(),
                            operation: "Deleting".to_string(),
                            done: false,
                            cancelled: false,
                            started_at: std::time::Instant::now(),
                            bytes_transferred: 0,
                            bytes_total: 0,
                        });
                    }
                    let host = host.clone();
                    let password = self.password.clone();
                    let progress = self.transfer_progress.clone();
                    // Collect is_dir flags so the async fn knows what each path is
                    let paths_with_type: Vec<(String, bool)> = pending
                        .paths
                        .iter()
                        .map(|p| {
                            let is_dir = self
                                .files
                                .iter()
                                .find(|f| &f.path == p)
                                .map(|f| f.is_dir)
                                .unwrap_or(false);
                            (p.clone(), is_dir)
                        })
                        .collect();
                    Task::perform(
                        delete_ftp(host, paths_with_type, password, progress),
                        RemoteBrowserMessage::DeleteComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::DeleteComplete(result) => {
                if let Ok(mut g) = self.transfer_progress.lock() {
                    *g = None;
                }
                self.checked_files.clear();
                match result {
                    Ok(msg) => {
                        self.status_message = Some(msg);
                        return self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection);
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Delete failed: {}", e));
                    }
                }
                Task::none()
            }

            // ── Rename ───────────────────────────────────────────────────────
            RemoteBrowserMessage::RenameFile(path) => {
                let current_name = path.rsplit('/').next().unwrap_or("").to_string();
                self.rename_pending = Some(RenamePending {
                    original_path: path,
                    new_name: current_name,
                });
                Task::none()
            }

            RemoteBrowserMessage::RenameInputChanged(value) => {
                if let Some(ref mut rp) = self.rename_pending {
                    rp.new_name = value;
                }
                Task::none()
            }

            RemoteBrowserMessage::RenameCancel => {
                self.rename_pending = None;
                Task::none()
            }

            RemoteBrowserMessage::RenameConfirm => {
                let pending = match self.rename_pending.take() {
                    Some(p) => p,
                    None => return Task::none(),
                };
                if pending.new_name.trim().is_empty() {
                    self.status_message = Some("Name cannot be empty".to_string());
                    return Task::none();
                }
                // Build new path: same parent dir, new name
                let parent = pending
                    .original_path
                    .rsplit_once('/')
                    .map(|(p, _)| p)
                    .unwrap_or("/");
                let new_path = if parent == "" || parent == "/" {
                    format!("/{}", pending.new_name.trim())
                } else {
                    format!("{}/{}", parent, pending.new_name.trim())
                };
                if new_path == pending.original_path {
                    self.rename_pending = None;
                    return Task::none();
                }
                if let Some(host) = &self.host_address {
                    self.status_message =
                        Some(format!("Renaming to {}...", pending.new_name.trim()));
                    let host = host.clone();
                    let password = self.password.clone();
                    let old = pending.original_path.clone();
                    Task::perform(
                        rename_ftp(host, old, new_path, password),
                        RemoteBrowserMessage::RenameComplete,
                    )
                } else {
                    self.status_message = Some("Not connected".to_string());
                    Task::none()
                }
            }

            RemoteBrowserMessage::RenameComplete(result) => {
                match result {
                    Ok(msg) => {
                        self.status_message = Some(msg);
                        return self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection);
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Rename failed: {}", e));
                    }
                }
                Task::none()
            }

            RemoteBrowserMessage::SortBy(col) => {
                if self.sort_column == col {
                    self.sort_order = self.sort_order.toggle();
                } else {
                    self.sort_column = col;
                    self.sort_order = crate::file_types::SortOrder::Ascending;
                }
                self.sort_files();
                Task::none()
            }

            RemoteBrowserMessage::DriveSelected(drive) => {
                self.selected_drive = drive;
                Task::none()
            }

            // ── Create Directory ─────────────────────────────────────────────
            RemoteBrowserMessage::ShowCreateDir => {
                self.show_create_dir = true;
                self.create_dir_name = String::new();
                Task::none()
            }
            RemoteBrowserMessage::CreateDirNameChanged(name) => {
                self.create_dir_name = name;
                Task::none()
            }
            RemoteBrowserMessage::CreateDirCancel => {
                self.show_create_dir = false;
                Task::none()
            }
            RemoteBrowserMessage::CreateDirConfirm => {
                if self.create_dir_name.trim().is_empty() {
                    return Task::none();
                }
                let dir_name = self.create_dir_name.trim().to_string();
                let remote_path =
                    format!("{}/{}", self.current_path.trim_end_matches('/'), dir_name);
                let host = self.host_address.clone().unwrap_or_default();
                let password = self.password.clone();
                self.show_create_dir = false;

                Task::perform(
                    crate::ftp_ops::mkdir_ftp(host, remote_path, password),
                    RemoteBrowserMessage::CreateDirComplete,
                )
            }
            RemoteBrowserMessage::CreateDirComplete(result) => {
                match result {
                    Ok(msg) => {
                        self.status_message = Some(msg);
                        // Refresh files to show new directory
                        return self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection);
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Error: {}", e));
                    }
                }
                Task::none()
            }

            // Handled by the app (it owns Settings); no-op here.
            RemoteBrowserMessage::AddAsGameLibrary => Task::none(),

            // ── Favorites ────────────────────────────────────────────────
            RemoteBrowserMessage::ToggleCurrentFavorite => {
                let path = self.current_path.clone();
                let now_fav = self.toggle_favorite_path(path);
                self.status_message = Some(
                    if now_fav {
                        "★ Added to favorites"
                    } else {
                        "Removed from favorites"
                    }
                    .to_string(),
                );
                Task::none()
            }
            RemoteBrowserMessage::ToggleFavorite(path) => {
                let label = remote_basename(&path);
                let now_fav = self.toggle_favorite_path(path);
                self.context_menu_for = None;
                self.status_message = Some(if now_fav {
                    format!("★ {}", label)
                } else {
                    format!("Removed: {}", label)
                });
                Task::none()
            }
            RemoteBrowserMessage::OpenContextMenu(path) => {
                self.context_menu_for = Some(path);
                Task::none()
            }
            RemoteBrowserMessage::LoadDriveRom(path, drive) => {
                self.context_menu_for = None;
                let Some(host) = self.host_address.clone() else {
                    return Task::none();
                };
                let password = self.password.clone();
                self.status_message = Some(format!(
                    "Loading {} into Drive {}…",
                    remote_basename(&path),
                    drive.to_uppercase()
                ));
                Task::perform(
                    async move {
                        // `host_address` is stored bare; the api layer builds
                        // the URL from a scheme-qualified host.
                        crate::api::load_drive_rom_async(
                            &format!("http://{}", host),
                            &drive,
                            &path,
                            password.as_deref(),
                        )
                        .await
                    },
                    RemoteBrowserMessage::LoadDriveRomComplete,
                )
            }
            RemoteBrowserMessage::LoadDriveRomComplete(result) => {
                self.status_message = Some(match result {
                    Ok(msg) => msg,
                    Err(e) => e,
                });
                Task::none()
            }
            RemoteBrowserMessage::CloseContextMenu => {
                self.context_menu_for = None;
                Task::none()
            }
            RemoteBrowserMessage::PathInputChanged(value) => {
                self.path_input = value;
                Task::none()
            }
            RemoteBrowserMessage::PathInputSubmit => {
                let mut trimmed = self.path_input.trim().to_string();
                if trimmed.is_empty() {
                    return Task::none();
                }
                if !trimmed.starts_with('/') {
                    // Device paths are always absolute; missing leading
                    // slash is the most common typo — fix it silently.
                    trimmed = format!("/{}", trimmed);
                }
                self.current_path = trimmed;
                self.checked_files.clear();
                self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection)
            }
            RemoteBrowserMessage::NavigateToFavorite(path) => {
                // Mark this favorite as "under test" — if the listing fails
                // we'll know it's the one to drop, and the result handler
                // can act without us threading more state through Task.
                self.pending_favorite_check = Some(path.clone());
                self.current_path = path;
                self.checked_files.clear();
                self.update_impl(RemoteBrowserMessage::RefreshFiles, _connection)
            }
        }
    }

    fn persist_favorites(&self) {
        crate::folder_favorites::save(FAVORITES_FILE, &self.favorites);
    }

    fn is_favorite(&self, path: &str) -> bool {
        self.favorites.iter().any(|p| p == path)
    }

    /// Toggle a path in the favorites list. Returns whether the path is now
    /// favorited (true) or just got removed (false).
    fn toggle_favorite_path(&mut self, path: String) -> bool {
        if let Some(pos) = self.favorites.iter().position(|p| *p == path) {
            self.favorites.remove(pos);
            self.persist_favorites();
            false
        } else {
            self.favorites.push(path);
            self.persist_favorites();
            true
        }
    }

    fn sort_files(&mut self) {
        use crate::file_types::{SortColumn, SortOrder};
        let col = self.sort_column;
        let ord = self.sort_order;
        self.files.sort_by(|a, b| {
            // Directories always come first
            match (a.is_dir, b.is_dir) {
                (true, false) => return std::cmp::Ordering::Less,
                (false, true) => return std::cmp::Ordering::Greater,
                _ => {}
            }
            let cmp = match col {
                SortColumn::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortColumn::Size => a.size.cmp(&b.size),
                SortColumn::Type => {
                    let ext_a = a.name.rsplit('.').next().unwrap_or("").to_lowercase();
                    let ext_b = b.name.rsplit('.').next().unwrap_or("").to_lowercase();
                    ext_a.cmp(&ext_b)
                }
            };
            if ord == SortOrder::Descending {
                cmp.reverse()
            } else {
                cmp
            }
        });
    }

    // ── Builder helper methods for Total Commander-style layout ──────────

    fn build_nav_row(&self, font_size: u32) -> Element<'_, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;

        let mut items: Vec<Element<'_, RemoteBrowserMessage>> = Vec::new();
        items.push(
            tooltip(
                button(text("⬆").size(font_size))
                    .on_press(RemoteBrowserMessage::NavigateUp)
                    .padding([4, 8])
                    .style(crate::styles::nav_button),
                "Go to parent folder",
                tooltip::Position::Bottom,
            )
            .style(crate::styles::subtle_tooltip)
            .into(),
        );
        // Editable path field — Ctrl+L (in main.rs) focuses this. Enter
        // submits and re-runs the FTP listing for the typed path.
        items.push(
            iced::widget::text_input("/SD/path", &self.path_input)
                .id(iced::widget::Id::new(PATH_INPUT_ID))
                .on_input(RemoteBrowserMessage::PathInputChanged)
                .on_submit(RemoteBrowserMessage::PathInputSubmit)
                .size(small)
                .padding(4)
                .width(Length::Fill)
                .into(),
        );

        // ── Favorites: ★ for current path + dropdown when non-empty ──
        let is_fav = self.is_favorite(&self.current_path);
        items.push(
            tooltip(
                button(text(if is_fav { "★" } else { "☆" }).size(small))
                    .on_press(RemoteBrowserMessage::ToggleCurrentFavorite)
                    .padding([2, 6])
                    .style(crate::styles::nav_button),
                if is_fav {
                    "Remove this folder from favorites"
                } else {
                    "Add this folder to favorites"
                },
                tooltip::Position::Bottom,
            )
            .style(crate::styles::subtle_tooltip)
            .into(),
        );

        // Register the current folder as a Game Mode library root.
        items.push(
            tooltip(
                button(text("🎮+").size(small))
                    .on_press(RemoteBrowserMessage::AddAsGameLibrary)
                    .padding([2, 6])
                    .style(crate::styles::nav_button),
                "Add this folder as a Game Mode library",
                tooltip::Position::Bottom,
            )
            .style(crate::styles::subtle_tooltip)
            .into(),
        );

        if !self.favorites.is_empty() {
            let choices: Vec<RemoteFavoriteChoice> = self
                .favorites
                .iter()
                .map(|p| RemoteFavoriteChoice {
                    label: remote_favorite_label(p),
                    path: p.clone(),
                })
                .collect();
            items.push(
                iced::widget::pick_list(choices, None::<RemoteFavoriteChoice>, |c| {
                    RemoteBrowserMessage::NavigateToFavorite(c.path)
                })
                .placeholder(format!("⭐ Favorites ({})", self.favorites.len()))
                .text_size(small)
                .padding([2, 6])
                .into(),
            );
        }

        items.push(
            tooltip(
                button(text("📁+").size(small))
                    .on_press(RemoteBrowserMessage::ShowCreateDir)
                    .padding([2, 6])
                    .style(crate::styles::nav_button),
                "Create a new folder on the device",
                tooltip::Position::Bottom,
            )
            .style(crate::styles::subtle_tooltip)
            .into(),
        );
        items.push(
            tooltip(
                button(text("⟳").size(small))
                    .on_press(RemoteBrowserMessage::RefreshFiles)
                    .padding([2, 6])
                    .style(crate::styles::nav_button),
                "Refresh file listing",
                tooltip::Position::Bottom,
            )
            .style(crate::styles::subtle_tooltip)
            .into(),
        );

        iced::widget::Row::with_children(items)
            .spacing(5)
            .align_y(iced::Alignment::Center)
            .into()
    }

    fn build_quick_nav_row(&self, font_size: u32) -> Element<'_, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;
        let mut nav = row![tooltip(
            button(text("/").size(small))
                .on_press(RemoteBrowserMessage::NavigateToPath("/".to_string()))
                .padding([2, 6])
                .style(crate::styles::nav_button),
            "Root directory",
            tooltip::Position::Bottom,
        )
        .style(crate::styles::subtle_tooltip),]
        .spacing(3)
        .align_y(iced::Alignment::Center);

        if self.root_dirs.is_empty() {
            // Fallback: show default drives before first root listing
            for name in &["Usb0", "SD"] {
                let path = format!("/{}", name);
                nav = nav.push(
                    tooltip(
                        button(text(*name).size(small))
                            .on_press(RemoteBrowserMessage::NavigateToPath(path))
                            .padding([2, 6])
                            .style(crate::styles::nav_button),
                        *name,
                        tooltip::Position::Bottom,
                    )
                    .style(crate::styles::subtle_tooltip),
                );
            }
        } else {
            // Show actual root directories from the device
            for dir_name in &self.root_dirs {
                let path = format!("/{}", dir_name);
                nav = nav.push(
                    tooltip(
                        button(text(dir_name.as_str()).size(small))
                            .on_press(RemoteBrowserMessage::NavigateToPath(path))
                            .padding([2, 6])
                            .style(crate::styles::nav_button),
                        text(format!("Navigate to /{}", dir_name)).size(small),
                        tooltip::Position::Bottom,
                    )
                    .style(crate::styles::subtle_tooltip),
                );
            }
        }

        nav.into()
    }

    fn build_status_bar(&self, font_size: u32) -> Element<'_, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let tiny = fs.tiny;
        let small = fs.small;
        let file_count = self.files.len();
        let checked_count = self.checked_files.len();

        // Show progress bar during transfers (delegate to existing view_status_bar)
        if self.get_progress().is_some() {
            return self.view_status_bar(small);
        }

        if self.disk_info_loading || self.content_preview_loading {
            return self.view_status_bar(small);
        }

        let mut items = row![].spacing(8).align_y(iced::Alignment::Center);

        items = items.push(text(format!("{} files", file_count)).size(tiny));

        if checked_count > 0 {
            items = items.push(text("|").size(tiny));
            items = items.push(text(format!("{} sel", checked_count)).size(tiny));
        }

        items = items.push(
            pick_list(
                DriveOption::get_all(),
                Some(self.selected_drive.clone()),
                RemoteBrowserMessage::DriveSelected,
            )
            .placeholder("Drive")
            .text_size(tiny)
            .width(Length::Fixed(95.0)),
        );

        items = items.push(Space::new().width(Length::Fill));

        if self.is_connected {
            items = items.push(text("Connected").size(tiny));
        }

        items.into()
    }

    /// Inline context menu rendered directly under the right-clicked folder
    /// row. Two explicit actions: ★ toggle favorite, ✕ cancel.
    fn view_context_menu(&self, path: &str, font_size: u32) -> Element<'_, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let is_fav = self.is_favorite(path);
        let toggle_label = if is_fav {
            "☆ Remove from Favorites"
        } else {
            "★ Add to Favorites"
        };
        let label = remote_basename(path);
        let mut menu = row![
            text(format!("→ {}", label))
                .size(fs.tiny)
                .style(crate::styles::fg(iced::Color::from_rgb(0.55, 0.55, 0.6))),
            Space::new().width(Length::Fill),
        ]
        .spacing(6)
        .align_y(iced::Alignment::Center)
        .padding([3, 10]);

        // A ROM image on the device can be loaded straight into either drive —
        // the one route that needs no upload. Offered only for the extensions a
        // drive ROM actually uses, so the menu stays short everywhere else.
        if looks_like_drive_rom(&label) {
            menu = menu.push(text("Load ROM:").size(fs.tiny));
            for drive in ["a", "b"] {
                menu = menu.push(
                    button(text(format!("Drive {}", drive.to_uppercase())).size(fs.small))
                        .on_press(RemoteBrowserMessage::LoadDriveRom(
                            path.to_string(),
                            drive.to_string(),
                        ))
                        .padding([3, 8]),
                );
            }
        }

        let menu = menu
            .push(
                button(text(toggle_label).size(fs.small))
                    .on_press(RemoteBrowserMessage::ToggleFavorite(path.to_string()))
                    .padding([3, 8]),
            )
            .push(
                button(text("✕ Cancel").size(fs.small))
                    .on_press(RemoteBrowserMessage::CloseContextMenu)
                    .padding([3, 8])
                    .style(iced::widget::button::text),
            );
        container(menu)
            .style(|theme| container::Style {
                background: Some(iced::Background::Color(crate::styles::surface_on(
                    theme,
                    iced::Color::from_rgba(0.18, 0.20, 0.28, 0.95),
                ))),
                border: iced::Border {
                    color: iced::Color::from_rgba(0.45, 0.52, 0.85, 0.5),
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..Default::default()
            })
            .width(Length::Fill)
            .into()
    }

    fn build_column_headers(&self, font_size: u32) -> Element<'_, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;

        let name_indicator = if self.sort_column == crate::file_types::SortColumn::Name {
            self.sort_order.indicator()
        } else {
            ""
        };
        let size_indicator = if self.sort_column == crate::file_types::SortColumn::Size {
            self.sort_order.indicator()
        } else {
            ""
        };
        let type_indicator = if self.sort_column == crate::file_types::SortColumn::Type {
            self.sort_order.indicator()
        } else {
            ""
        };

        row![
            Space::new().width(24), // checkbox space
            button(text(format!("Name{}", name_indicator)).size(small))
                .on_press(RemoteBrowserMessage::SortBy(
                    crate::file_types::SortColumn::Name
                ))
                .padding([2, 4])
                .style(button::text),
            Space::new().width(Length::Fill),
            button(text(format!("Size{}", size_indicator)).size(small))
                .on_press(RemoteBrowserMessage::SortBy(
                    crate::file_types::SortColumn::Size
                ))
                .padding([2, 4])
                .width(Length::Fixed(65.0))
                .style(button::text),
            button(text(format!("Type{}", type_indicator)).size(small))
                .on_press(RemoteBrowserMessage::SortBy(
                    crate::file_types::SortColumn::Type
                ))
                .padding([2, 4])
                .width(Length::Fixed(35.0))
                .style(button::text),
            Space::new().width(Length::Shrink), // action buttons space
        ]
        .spacing(4)
        .align_y(iced::Alignment::Center)
        .into()
    }

    pub fn view(&self, font_size: u32) -> Element<'_, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;
        let normal = fs.normal;
        let tiny = fs.tiny;

        // ── Delete confirm dialog — shown over everything else ─────────────
        if let Some(ref dp) = self.delete_pending {
            let dialog = self.view_delete_confirm_dialog(dp, font_size);
            return column![
                self.build_nav_row(font_size),
                self.build_quick_nav_row(font_size),
                dialog,
                self.build_status_bar(font_size),
            ]
            .spacing(2)
            .padding(5)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        }

        // ── Rename dialog ─────────────────────────────────────────────────
        if let Some(ref rp) = self.rename_pending {
            let dialog = self.view_rename_dialog(rp, font_size);
            return column![
                self.build_nav_row(font_size),
                self.build_quick_nav_row(font_size),
                dialog,
                self.build_status_bar(font_size),
            ]
            .spacing(2)
            .padding(5)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        }

        if self.show_create_disk {
            let dialog = self.view_create_disk_dialog(font_size);
            return column![
                self.build_nav_row(font_size),
                self.build_quick_nav_row(font_size),
                dialog,
                self.build_status_bar(font_size),
            ]
            .spacing(2)
            .padding(5)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        }

        // ── Create directory dialog ────────────────────────────────────────
        if self.show_create_dir {
            let small = fs.small;
            let dialog = container(
                column![
                    text("Create Directory").size(font_size),
                    row![
                        text("Name:").size(small),
                        text_input("directory name...", &self.create_dir_name)
                            .on_input(RemoteBrowserMessage::CreateDirNameChanged)
                            .on_submit(RemoteBrowserMessage::CreateDirConfirm)
                            .size(small as f32)
                            .padding(4)
                            .width(Length::Fixed(200.0)),
                    ]
                    .spacing(8)
                    .align_y(iced::Alignment::Center),
                    row![
                        button(text("Create").size(small))
                            .on_press(RemoteBrowserMessage::CreateDirConfirm)
                            .padding([5, 15])
                            .style(button::secondary),
                        button(text("Cancel").size(small))
                            .on_press(RemoteBrowserMessage::CreateDirCancel)
                            .padding([5, 15])
                            .style(button::secondary),
                    ]
                    .spacing(10),
                ]
                .spacing(10)
                .padding(15),
            )
            .style(crate::styles::subtle_tooltip)
            .width(Length::Fill);

            return column![
                self.build_nav_row(font_size),
                self.build_quick_nav_row(font_size),
                dialog,
                self.build_status_bar(font_size),
            ]
            .spacing(2)
            .padding(5)
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
        }

        if let Some(disk_info) = &self.disk_info_popup {
            let popup = self.view_disk_info_popup(disk_info, font_size);
            return column![
                self.build_nav_row(font_size),
                self.build_quick_nav_row(font_size),
                popup,
                self.build_status_bar(font_size),
            ]
            .spacing(2)
            .padding(5)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::Alignment::Center)
            .into();
        }

        if self.content_preview_loading {
            let loading_panel = container(
                column![
                    text("Downloading...").size(normal),
                    text(self.content_preview_path.as_deref().unwrap_or("")).size(small),
                ]
                .spacing(10)
                .align_x(iced::Alignment::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(crate::styles::subtle_tooltip);
            return column![
                self.build_nav_row(font_size),
                self.build_quick_nav_row(font_size),
                loading_panel,
                self.build_status_bar(font_size),
            ]
            .spacing(2)
            .padding(5)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::Alignment::Center)
            .into();
        }

        if let Some(content_preview) = &self.content_preview {
            let popup = self.view_content_preview_popup(content_preview, font_size);
            return column![
                self.build_nav_row(font_size),
                self.build_quick_nav_row(font_size),
                popup,
                self.build_status_bar(font_size),
            ]
            .spacing(2)
            .padding(5)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::Alignment::Center)
            .into();
        }

        // ── File list ─────────────────────────────────────────────────────
        let file_list: Element<'_, RemoteBrowserMessage> = if self.files.is_empty() {
            if self.is_loading {
                text("Loading...").size(normal).into()
            } else if !self.is_connected {
                text("Connect to Ultimate64 to browse files")
                    .size(normal)
                    .into()
            } else {
                text("Empty directory").size(normal).into()
            }
        } else {
            let filtered_files: Vec<&RemoteFileEntry> = self
                .files
                .iter()
                .filter(|f| {
                    self.filter.is_empty()
                        || f.name.to_lowercase().contains(&self.filter.to_lowercase())
                })
                .collect();

            let mut items: Vec<Element<'_, RemoteBrowserMessage>> = Vec::new();

            for (i, entry) in filtered_files.iter().enumerate() {
                if i > 0 {
                    items.push(rule::horizontal(1).into());
                }

                let type_label = if entry.is_dir {
                    ""
                } else {
                    get_file_icon(&entry.name)
                };

                // Char-aware truncation — byte-index slicing panics on
                // multi-byte UTF-8 filenames (umlauts, accents, emoji,
                // CJK, …) when the cut lands mid-codepoint.
                let max_name_len = 45;
                let display_name = crate::string_utils::truncate_string(&entry.name, max_name_len);

                let can_show_disk_info = {
                    let lower = entry.name.to_lowercase();
                    lower.ends_with(".d64") || lower.ends_with(".d71")
                };
                let ext_for_disk = entry.name.rsplit('.').next().unwrap_or("").to_lowercase();
                let _is_disk_image = crate::file_types::is_disk_image(&ext_for_disk);
                let is_text_file = is_remote_text_file(&entry.name);
                let is_image_file = is_remote_image_file(&entry.name);
                let is_pdf_file = is_remote_pdf_file(&entry.name);

                let ext = entry.name.to_lowercase();
                let action_button: Element<'_, RemoteBrowserMessage> = if entry.is_dir {
                    Space::new().width(0).into()
                } else if ext.ends_with(".prg") {
                    row![
                        tooltip(
                            button(text("Run").size(small))
                                .on_press(RemoteBrowserMessage::RunPrg(entry.path.clone()))
                                .padding([2, 8])
                                .style(crate::styles::action_button),
                            "Load and run PRG file",
                            tooltip::Position::Top,
                        )
                        .style(crate::styles::subtle_tooltip),
                        tooltip(
                            button(text("Load").size(small))
                                .on_press(RemoteBrowserMessage::LoadPrg(entry.path.clone()))
                                .padding([2, 8])
                                .style(crate::styles::nav_button),
                            "Load PRG into memory without running",
                            tooltip::Position::Top,
                        )
                        .style(crate::styles::subtle_tooltip),
                    ]
                    .spacing(4)
                    .into()
                } else if ext.ends_with(".crt") {
                    tooltip(
                        button(text("Run").size(small))
                            .on_press(RemoteBrowserMessage::RunCrt(entry.path.clone()))
                            .padding([2, 8])
                            .style(crate::styles::action_button),
                        "Load cartridge image",
                        tooltip::Position::Top,
                    )
                    .style(crate::styles::subtle_tooltip)
                    .into()
                } else if ext.ends_with(".sid") {
                    tooltip(
                        button(text("Play").size(small))
                            .on_press(RemoteBrowserMessage::PlaySid(entry.path.clone()))
                            .padding([2, 8])
                            .style(crate::styles::action_button),
                        "Play SID music",
                        tooltip::Position::Top,
                    )
                    .style(crate::styles::subtle_tooltip)
                    .into()
                } else if ext.ends_with(".mod") || ext.ends_with(".xm") || ext.ends_with(".s3m") {
                    tooltip(
                        button(text("Play").size(small))
                            .on_press(RemoteBrowserMessage::PlayMod(entry.path.clone()))
                            .padding([2, 8])
                            .style(crate::styles::action_button),
                        "Play MOD/tracker music",
                        tooltip::Position::Top,
                    )
                    .style(crate::styles::subtle_tooltip)
                    .into()
                } else if ext.ends_with(".d64")
                    || ext.ends_with(".g64")
                    || ext.ends_with(".d71")
                    || ext.ends_with(".g71")
                    || ext.ends_with(".d81")
                {
                    let mut buttons = row![].spacing(2);
                    // Show disk info button for D64/D71 only (formats we can parse)
                    if can_show_disk_info {
                        buttons = buttons.push(
                            tooltip(
                                button(text("?").size(small))
                                    .on_press(RemoteBrowserMessage::ShowDiskInfo(
                                        entry.path.clone(),
                                    ))
                                    .padding([2, 5])
                                    .style(crate::styles::action_button),
                                "Show disk directory listing",
                                tooltip::Position::Top,
                            )
                            .style(crate::styles::subtle_tooltip),
                        );
                    }
                    let drive_str = self.selected_drive.to_drive_string();
                    let drive_label = match self.selected_drive {
                        DriveOption::A => "A",
                        DriveOption::B => "B",
                    };
                    buttons = buttons
                        .push(
                            tooltip(
                                button(text("Run").size(tiny))
                                    .on_press(RemoteBrowserMessage::RunDisk(
                                        entry.path.clone(),
                                        drive_str.clone(),
                                    ))
                                    .padding([2, 6])
                                    .style(crate::styles::action_button),
                                text(format!("Mount to Drive {} & run", drive_label)),
                                tooltip::Position::Top,
                            )
                            .style(crate::styles::subtle_tooltip),
                        )
                        .push(
                            tooltip(
                                button(text(format!("{}:RW", drive_label)).size(tiny))
                                    .on_press(RemoteBrowserMessage::MountDisk(
                                        entry.path.clone(),
                                        drive_str.clone(),
                                        "readwrite".to_string(),
                                    ))
                                    .padding([2, 4])
                                    .style(crate::styles::action_button),
                                text(format!("Mount to Drive {} (Read/Write)", drive_label)),
                                tooltip::Position::Top,
                            )
                            .style(crate::styles::subtle_tooltip),
                        )
                        .push(
                            tooltip(
                                button(text(format!("{}:RO", drive_label)).size(tiny))
                                    .on_press(RemoteBrowserMessage::MountDisk(
                                        entry.path.clone(),
                                        drive_str,
                                        "readonly".to_string(),
                                    ))
                                    .padding([2, 4])
                                    .style(crate::styles::action_button),
                                text(format!("Mount to Drive {} (Read Only)", drive_label)),
                                tooltip::Position::Top,
                            )
                            .style(crate::styles::subtle_tooltip),
                        );
                    buttons.into()
                } else if is_text_file || is_image_file || is_pdf_file {
                    tooltip(
                        button(text("View").size(small))
                            .on_press(RemoteBrowserMessage::ShowContentPreview(entry.path.clone()))
                            .padding([2, 8])
                            .style(crate::styles::action_button),
                        if is_text_file {
                            "View text content"
                        } else if is_image_file {
                            "View image"
                        } else {
                            "View PDF"
                        },
                        tooltip::Position::Top,
                    )
                    .style(crate::styles::subtle_tooltip)
                    .into()
                } else {
                    iced::widget::Space::new().width(0).into()
                };

                let is_truncated = entry.name.len() > max_name_len;
                let filename_button = button(text(display_name.clone()).size(normal))
                    .on_press(RemoteBrowserMessage::FileSelected(entry.path.clone()))
                    .padding([4, 6])
                    .width(Length::Fill)
                    .style(button::text);

                let filename_element: Element<'_, RemoteBrowserMessage> = if is_truncated {
                    tooltip(
                        filename_button,
                        text(&entry.name).size(normal),
                        tooltip::Position::Top,
                    )
                    .style(crate::styles::subtle_tooltip)
                    .into()
                } else {
                    filename_button.into()
                };

                let is_checked = self.checked_files.contains(&entry.path);
                let path_for_check = entry.path.clone();
                let checkbox_element: Element<'_, RemoteBrowserMessage> = checkbox(is_checked)
                    .on_toggle(move |checked| {
                        RemoteBrowserMessage::ToggleFileCheck(path_for_check.clone(), checked)
                    })
                    .size(fs.large)
                    .into();

                let size_text: Element<'_, RemoteBrowserMessage> = if entry.is_dir {
                    text("<DIR>").size(tiny).width(Length::Fixed(65.0)).into()
                } else {
                    text(crate::file_types::format_file_size(entry.size))
                        .size(tiny)
                        .width(Length::Fixed(65.0))
                        .into()
                };

                let file_row = row![
                    checkbox_element,
                    filename_element,
                    size_text,
                    text(type_label).size(tiny).width(Length::Fixed(35.0)),
                    action_button,
                ]
                .spacing(4)
                .align_y(iced::Alignment::Center)
                .padding([2, 4]);

                // Right-click on a directory row opens an inline context
                // menu — the favorite toggle is a separate explicit click,
                // so a stray right-click never alters favorites.
                let row_element: Element<'_, RemoteBrowserMessage> = if entry.is_dir {
                    iced::widget::mouse_area(file_row)
                        .on_right_press(RemoteBrowserMessage::OpenContextMenu(entry.path.clone()))
                        .into()
                } else {
                    file_row.into()
                };
                items.push(row_element);
                if let Some(target) = &self.context_menu_for {
                    if target == &entry.path {
                        items.push(self.view_context_menu(target, font_size));
                    }
                }
            }

            scrollable(
                Column::with_children(items)
                    .spacing(0)
                    .padding(iced::Padding::ZERO.right(12)),
            )
            .height(Length::Fill)
            .into()
        };

        column![
            self.build_nav_row(font_size),
            self.build_quick_nav_row(font_size),
            self.build_column_headers(font_size),
            rule::horizontal(1),
            file_list,
            rule::horizontal(1),
            self.build_status_bar(font_size),
        ]
        .spacing(2)
        .padding(5)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    // ── Delete confirm dialog ─────────────────────────────────────────────────

    fn view_delete_confirm_dialog<'a>(
        &self,
        dp: &'a DeletePending,
        font_size: u32,
    ) -> Element<'a, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;
        let normal = fs.normal;

        let header = row![
            text("⚠ Confirm Delete").size(normal),
            Space::new().width(Length::Fill),
        ]
        .align_y(iced::Alignment::Center);

        // List up to 8 paths, then summarise the rest
        let mut path_items: Vec<Element<'_, RemoteBrowserMessage>> = dp
            .paths
            .iter()
            .take(8)
            .map(|p| {
                text(p.rsplit('/').next().unwrap_or(p))
                    .size(small)
                    .style(crate::styles::fg(iced::Color::from_rgb(0.8, 0.8, 0.8)))
                    .into()
            })
            .collect();
        if dp.paths.len() > 8 {
            path_items.push(
                text(format!("… and {} more", dp.paths.len() - 8))
                    .size(small)
                    .style(crate::styles::fg(iced::Color::from_rgb(0.6, 0.6, 0.6)))
                    .into(),
            );
        }

        let buttons = row![
            button(text("Cancel").size(normal))
                .on_press(RemoteBrowserMessage::DeleteCancel)
                .padding([6, 16])
                .style(button::secondary),
            Space::new().width(10),
            button(text("🗑 Delete").size(normal))
                .on_press(RemoteBrowserMessage::DeleteConfirm)
                .padding([6, 16])
                .style(button::secondary),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        container(
            column![
                header,
                rule::horizontal(1),
                text(&dp.summary)
                    .size(normal)
                    .style(crate::styles::fg(iced::Color::from_rgb(1.0, 0.6, 0.3))),
                Column::with_children(path_items).spacing(2).padding([4, 8]),
                text("This cannot be undone.")
                    .size(small)
                    .style(crate::styles::fg(iced::Color::from_rgb(0.7, 0.3, 0.3))),
                rule::horizontal(1),
                row![Space::new().width(Length::Fill), buttons].padding([4, 0]),
            ]
            .spacing(8)
            .padding(12),
        )
        .width(Length::Fill)
        .style(crate::styles::subtle_tooltip)
        .into()
    }

    // ── Rename dialog ─────────────────────────────────────────────────────────

    fn view_rename_dialog<'a>(
        &self,
        rp: &'a RenamePending,
        font_size: u32,
    ) -> Element<'a, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;
        let normal = fs.normal;
        let tiny = fs.tiny;

        let original_name = rp
            .original_path
            .rsplit('/')
            .next()
            .unwrap_or(&rp.original_path);

        let header = row![
            text("✎ Rename").size(normal),
            Space::new().width(Length::Fill),
            button(text("✖ Cancel").size(small))
                .on_press(RemoteBrowserMessage::RenameCancel)
                .padding([4, 10]),
        ]
        .align_y(iced::Alignment::Center)
        .spacing(5);

        let from_row = row![
            text("From:").size(small).width(Length::Fixed(55.0)),
            text(original_name)
                .size(normal)
                .style(crate::styles::fg(iced::Color::from_rgb(0.7, 0.7, 0.7))),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        let to_row = row![
            text("To:").size(small).width(Length::Fixed(55.0)),
            text_input("new name...", &rp.new_name)
                .on_input(RemoteBrowserMessage::RenameInputChanged)
                .on_submit(RemoteBrowserMessage::RenameConfirm)
                .size(normal)
                .padding(6)
                .width(Length::Fill),
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center);

        let can_rename = !rp.new_name.trim().is_empty() && rp.new_name.trim() != original_name;

        let confirm_btn = if can_rename {
            button(text("✔ Rename").size(normal))
                .on_press(RemoteBrowserMessage::RenameConfirm)
                .padding([6, 16])
        } else {
            button(text("✔ Rename").size(normal)).padding([6, 16])
        };

        let hint = text("Press Enter or click Rename to confirm.")
            .size(tiny)
            .style(crate::styles::fg(iced::Color::from_rgb(0.5, 0.5, 0.5)));

        container(
            column![
                header,
                rule::horizontal(1),
                from_row,
                to_row,
                hint,
                rule::horizontal(1),
                row![Space::new().width(Length::Fill), confirm_btn].padding([4, 0]),
            ]
            .spacing(8)
            .padding(12),
        )
        .width(Length::Fill)
        .style(crate::styles::subtle_tooltip)
        .into()
    }

    /// Build the status bar element — shows progress bar during transfers,
    /// "Loading..." during popup loads, or the regular status message.
    fn view_status_bar(&self, small: u32) -> Element<'_, RemoteBrowserMessage> {
        if let Some(prog) = self.get_progress() {
            let file_display = if prog.current_file.len() > 30 {
                format!("...{}", &prog.current_file[prog.current_file.len() - 27..])
            } else {
                prog.current_file.clone()
            };

            if prog.total > 0 {
                let pct = prog.current as f32 / prog.total as f32;
                column![
                    row![
                        text(format!(
                            "{} ({}/{})",
                            prog.operation, prog.current, prog.total
                        ))
                        .size(small),
                        Space::new().width(Length::Fill),
                        text(file_display).size(small),
                    ]
                    .spacing(5),
                    container(progress_bar(0.0..=1.0, pct)).height(Length::Fixed(6.0)),
                ]
                .spacing(2)
                .into()
            } else {
                column![
                    row![
                        text(format!("{} ({} files)", prog.operation, prog.current)).size(small),
                        Space::new().width(Length::Fill),
                        text(file_display).size(small),
                    ]
                    .spacing(5),
                    container(progress_bar(0.0..=1.0, 1.0)).height(Length::Fixed(6.0)),
                ]
                .spacing(2)
                .into()
            }
        } else if self.disk_info_loading || self.content_preview_loading {
            text("Loading...").size(small).into()
        } else {
            text(self.status_message.as_deref().unwrap_or(""))
                .size(small)
                .into()
        }
    }

    fn view_create_disk_dialog(&self, font_size: u32) -> Element<'_, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;
        let normal = fs.normal;
        let tiny = fs.tiny;

        let header = row![
            text("💾 Create New Disk Image").size(normal),
            Space::new().width(Length::Fill),
            button(text("✖ Cancel").size(small))
                .on_press(RemoteBrowserMessage::CloseCreateDisk)
                .padding([4, 10]),
        ]
        .align_y(iced::Alignment::Center)
        .spacing(5);

        // D64·40 and DNP only exist as a device-side format call, so without
        // it they are shown struck through and unclickable rather than hidden:
        // a missing button reads as a missing feature, a disabled one as a
        // firmware requirement.
        let native = self.supports_native_disk_create();
        let mut type_row = row![text("Format:").size(small).width(Length::Fixed(70.0))]
            .spacing(5)
            .align_y(iced::Alignment::Center);
        for kind in DiskCreateType::ALL {
            let available = native || !kind.needs_device_format();
            let marker = if self.create_disk_type == kind {
                "●"
            } else {
                "○"
            };
            let mut btn = button(text(format!("{} {}", marker, kind.short_label())).size(small))
                .padding([4, 10]);
            if available {
                btn = btn.on_press(RemoteBrowserMessage::CreateDiskTypeChanged(kind));
            }
            type_row = type_row.push(btn);
        }
        let type_row = type_row
            .push(Space::new().width(10))
            .push(text(format!("({})", self.create_disk_type)).size(tiny));

        // Track count, for DNP only. Laid out as its own row so the dialog's
        // other fields keep their positions when the format changes.
        let tracks_row: Element<'_, RemoteBrowserMessage> =
            if self.create_disk_type.takes_track_count() {
                let size_hint = match crate::ftp_ops::parse_dnp_tracks(&self.create_disk_tracks) {
                    Ok(t) => format!("{} × 64 KB = {}", t, crate::ftp_ops::dnp_size_label(t)),
                    Err(_) => format!(
                        "{}–{} tracks",
                        crate::ftp_ops::DNP_TRACKS_MIN,
                        crate::ftp_ops::DNP_TRACKS_MAX
                    ),
                };
                row![
                    text("Tracks:").size(small).width(Length::Fixed(70.0)),
                    text_input("16", &self.create_disk_tracks)
                        .on_input(RemoteBrowserMessage::CreateDiskTracksChanged)
                        .on_submit(RemoteBrowserMessage::CreateDiskConfirm)
                        .size(normal)
                        .padding(4)
                        .width(Length::Fixed(80.0)),
                    Space::new().width(10),
                    text(size_hint).size(tiny),
                ]
                .spacing(5)
                .align_y(iced::Alignment::Center)
                .into()
            } else {
                Space::new().height(0).into()
            };

        let name_row = row![
            text("Name:").size(small).width(Length::Fixed(70.0)),
            text_input("DISK NAME (max 16 chars)", &self.create_disk_name)
                .on_input(RemoteBrowserMessage::CreateDiskNameChanged)
                .size(normal)
                .padding(4)
                .width(Length::Fixed(200.0)),
            Space::new().width(10),
            text(format!("{}/16 chars", self.create_disk_name.len())).size(tiny),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        let id_row = row![
            text("ID:").size(small).width(Length::Fixed(70.0)),
            text_input("XX XX", &self.create_disk_id)
                .on_input(RemoteBrowserMessage::CreateDiskIdChanged)
                .size(normal)
                .padding(4)
                .width(Length::Fixed(80.0)),
            Space::new().width(10),
            text("2-char ID + DOS type (e.g. 01 2A)").size(tiny),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        let dest_row = row![
            text("Dest:").size(small).width(Length::Fixed(70.0)),
            text(format!("{}/", self.current_path)).size(small),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        let safe_name = self.create_disk_name.replace(' ', "_");
        let filename_preview = format!("{}.{}", safe_name, self.create_disk_type.extension());

        let preview_row = row![
            text("File:").size(small).width(Length::Fixed(70.0)),
            text(filename_preview).size(small),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        let can_create =
            !self.create_disk_busy && !self.create_disk_name.is_empty() && self.is_connected;

        let confirm_btn = if can_create {
            button(
                text(if self.create_disk_busy {
                    "Creating…"
                } else {
                    "✔ Create & Upload"
                })
                .size(normal),
            )
            .on_press(RemoteBrowserMessage::CreateDiskConfirm)
            .padding([8, 20])
        } else {
            button(
                text(if self.create_disk_busy {
                    "Creating…"
                } else {
                    "✔ Create & Upload"
                })
                .size(normal),
            )
            .padding([8, 20])
        };

        container(
            column![
                header,
                rule::horizontal(1),
                column![
                    type_row,
                    tracks_row,
                    name_row,
                    id_row,
                    dest_row,
                    preview_row
                ]
                .spacing(10)
                .padding(10),
                rule::horizontal(1),
                row![Space::new().width(Length::Fill), confirm_btn].padding([5, 0]),
            ]
            .spacing(8)
            .padding(10),
        )
        .width(Length::Fill)
        .style(crate::styles::subtle_tooltip)
        .into()
    }

    fn view_disk_info_popup(
        &self,
        disk_info: &DiskInfo,
        font_size: u32,
    ) -> Element<'_, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;
        let normal = fs.normal;
        let tiny = fs.tiny;

        let header = row![
            text(format!("{} - ", disk_info.kind)).size(small),
            text(format!("\"{}\"", disk_info.name)).size(normal),
            Space::new().width(Length::Fill),
            text(format!("{} {}", disk_info.disk_id, disk_info.dos_type)).size(small),
            Space::new().width(10),
            tooltip(
                button(text("Close").size(small))
                    .on_press(RemoteBrowserMessage::CloseDiskInfo)
                    .padding([4, 10])
                    .style(button::secondary),
                "Close directory listing",
                tooltip::Position::Left,
            )
            .style(crate::styles::subtle_tooltip),
        ]
        .spacing(5)
        .align_y(iced::Alignment::Center);

        let listing: Element<'_, RemoteBrowserMessage> =
            if let Some(png_bytes) = &self.disk_listing_image {
                let handle = iced::widget::image::Handle::from_bytes(png_bytes.clone());
                scrollable(
                    container(
                        iced::widget::image(handle)
                            .width(Length::Fill)
                            .height(Length::Shrink),
                    )
                    .padding(4),
                )
                .height(Length::Fill)
                .into()
            } else {
                let mut items: Vec<Element<'_, RemoteBrowserMessage>> = Vec::new();
                for entry in &disk_info.entries {
                    let type_color = match entry.file_type {
                        FileType::Prg => iced::Color::from_rgb(0.5, 0.8, 0.5),
                        FileType::Seq => iced::Color::from_rgb(0.5, 0.5, 0.8),
                        FileType::Rel => iced::Color::from_rgb(0.8, 0.8, 0.5),
                        _ => iced::Color::from_rgb(0.6, 0.6, 0.6),
                    };
                    let lock_indicator = if entry.locked { " <" } else { "" };
                    let closed_indicator = if !entry.closed { "*" } else { "" };
                    items.push(
                        row![
                            text(format!("{:>4}", entry.size_blocks))
                                .size(tiny)
                                .width(Length::Fixed(35.0)),
                            text(format!("\"{}\"", entry.name))
                                .size(tiny)
                                .width(Length::Fill),
                            text(format!(
                                "{}{}{}",
                                closed_indicator, entry.file_type, lock_indicator
                            ))
                            .size(tiny)
                            .style(crate::styles::fg(type_color)),
                        ]
                        .spacing(5)
                        .align_y(iced::Alignment::Center)
                        .into(),
                    );
                }
                scrollable(
                    Column::with_children(items)
                        .spacing(2)
                        .padding(iced::Padding::ZERO.right(12)),
                )
                .height(Length::Fill)
                .into()
            };

        let footer = row![
            text(format!("{} BLOCKS FREE", disk_info.blocks_free)).size(small),
            Space::new().width(Length::Fill),
            text(format!("{} files", disk_info.entries.len())).size(tiny),
        ]
        .spacing(10);

        container(
            column![
                header,
                rule::horizontal(1),
                listing,
                rule::horizontal(1),
                footer
            ]
            .spacing(5)
            .padding(10),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(crate::styles::subtle_tooltip)
        .into()
    }

    fn view_content_preview_popup<'a>(
        &'a self,
        content: &'a ContentPreview,
        font_size: u32,
    ) -> Element<'a, RemoteBrowserMessage> {
        let fs = crate::styles::FontSizes::from_base(font_size);
        let small = fs.small;
        let normal = fs.normal;
        let tiny = fs.tiny;

        match content {
            ContentPreview::Text {
                filename,
                content,
                line_count,
            } => {
                // Char-aware truncation — byte-index slicing panics on
                // multi-byte UTF-8 filenames.
                let display_name = crate::string_utils::truncate_string(filename, 40);

                let header = row![
                    text("TEXT - ").size(small),
                    text(display_name).size(normal),
                    Space::new().width(Length::Fill),
                    text(format!("{} lines", line_count)).size(small),
                    Space::new().width(10),
                    tooltip(
                        button(text("Close").size(small))
                            .on_press(RemoteBrowserMessage::CloseContentPreview)
                            .padding([4, 10])
                            .style(button::secondary),
                        "Close text preview",
                        tooltip::Position::Left,
                    )
                    .style(crate::styles::subtle_tooltip),
                ]
                .spacing(5)
                .align_y(iced::Alignment::Center);

                let mut text_lines: Vec<Element<'_, RemoteBrowserMessage>> = Vec::new();
                for (i, line) in content.lines().enumerate() {
                    let line_row = row![
                        text(format!("{:>4}", i + 1))
                            .size(tiny)
                            .width(Length::Fixed(35.0))
                            .style(crate::styles::fg(iced::Color::from_rgb(0.5, 0.5, 0.5))),
                        text(line).size(tiny),
                    ]
                    .spacing(10);
                    text_lines.push(line_row.into());
                }

                let text_content = scrollable(
                    Column::with_children(text_lines)
                        .spacing(2)
                        .padding(iced::Padding::ZERO.right(12)),
                )
                .height(Length::Fill);

                container(
                    column![header, rule::horizontal(1), text_content]
                        .spacing(5)
                        .padding(10),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .style(crate::styles::subtle_tooltip)
                .into()
            }
            ContentPreview::Image {
                filename,
                data,
                width,
                height,
            } => {
                // Char-aware truncation — byte-index slicing panics on
                // multi-byte UTF-8 filenames.
                let display_name = crate::string_utils::truncate_string(filename, 40);

                let header = row![
                    text("IMAGE - ").size(small),
                    text(display_name).size(normal),
                    Space::new().width(Length::Fill),
                    text(format!("{}x{}", width, height)).size(small),
                    Space::new().width(10),
                    tooltip(
                        button(text("Close").size(small))
                            .on_press(RemoteBrowserMessage::CloseContentPreview)
                            .padding([4, 10])
                            .style(button::secondary),
                        "Close image preview",
                        tooltip::Position::Left,
                    )
                    .style(crate::styles::subtle_tooltip),
                ]
                .spacing(5)
                .align_y(iced::Alignment::Center);

                let image_handle = iced::widget::image::Handle::from_bytes(data.clone());
                let image_widget = iced::widget::image(image_handle)
                    .width(Length::Fill)
                    .height(Length::Fill);

                container(
                    column![
                        header,
                        rule::horizontal(1),
                        container(image_widget)
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .center_x(Length::Fill)
                            .center_y(Length::Fill),
                    ]
                    .spacing(5)
                    .padding(10),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .style(crate::styles::subtle_tooltip)
                .into()
            }
        }
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    pub fn get_selected_file(&self) -> Option<&str> {
        self.selected_file.as_deref()
    }

    pub fn get_current_path(&self) -> &str {
        &self.current_path
    }

    pub fn get_checked_files(&self) -> Vec<String> {
        self.checked_files.iter().cloned().collect()
    }

    /// Get checked items split into (file_paths, dir_paths)
    pub fn get_checked_files_and_dirs(&self) -> (Vec<String>, Vec<String>) {
        let mut files = Vec::new();
        let mut dirs = Vec::new();
        for path in &self.checked_files {
            if let Some(entry) = self.files.iter().find(|f| &f.path == path) {
                if entry.is_dir {
                    dirs.push(path.clone());
                } else {
                    files.push(path.clone());
                }
            } else {
                files.push(path.clone()); // assume file if not found
            }
        }
        (files, dirs)
    }

    #[allow(dead_code)]
    pub fn clear_checked(&mut self) {
        self.checked_files.clear();
    }

    /// Cancel any in-progress transfer and mark it done
    /// Hand out a clone of the transfer-progress handle so external upload
    /// tasks (e.g. drag-and-drop) can publish progress through the same
    /// channel the regular upload UI watches.
    pub fn transfer_progress_handle(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Option<TransferProgress>>> {
        self.transfer_progress.clone()
    }

    pub fn cancel_transfer(&self) {
        if let Ok(mut g) = self.transfer_progress.lock() {
            if let Some(ref mut p) = *g {
                p.cancelled = true;
                p.done = true;
            }
        }
    }

    pub fn subscription(&self) -> Subscription<RemoteBrowserMessage> {
        let has_progress = self
            .transfer_progress
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);

        let progress = if has_progress {
            iced::time::every(Duration::from_millis(250))
                .map(|_| RemoteBrowserMessage::ProgressTick)
        } else {
            Subscription::none()
        };
        // The Game Mode launcher drives its own animation tick while open.
        let game = self.game.subscription().map(RemoteBrowserMessage::Game);
        Subscription::batch([progress, game])
    }

    pub fn is_transferring(&self) -> bool {
        self.transfer_progress
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    fn get_progress(&self) -> Option<TransferProgress> {
        self.transfer_progress.lock().ok().and_then(|g| g.clone())
    }
}

// ─── Existing helpers (unchanged) ────────────────────────────────────────────

/// `pick_list` row for a favorited remote folder. Shows the basename;
/// `path` carries the full device path so navigation works.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteFavoriteChoice {
    label: String,
    path: String,
}

impl std::fmt::Display for RemoteFavoriteChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// The device create call that matches a dialog format choice.
///
/// `tracks` only reaches the request for a DNP, where the firmware requires it
/// and has no default; the other formats either take no track count or, for the
/// 40-track D64, carry it as part of the choice itself.
fn disk_kind_for(
    disk_type: crate::ftp_ops::DiskCreateType,
    tracks: u32,
) -> crate::api_315::DiskKind {
    use crate::api_315::DiskKind;
    use crate::ftp_ops::DiskCreateType;

    match disk_type {
        DiskCreateType::D64 => DiskKind::D64 { tracks: None },
        DiskCreateType::D64Ext40 => DiskKind::D64 { tracks: Some(40) },
        DiskCreateType::D71 => DiskKind::D71,
        DiskCreateType::D81 => DiskKind::D81,
        DiskCreateType::Dnp => DiskKind::Dnp { tracks },
    }
}

/// Format an empty disk image on the device itself (firmware 3.15+).
///
/// Replaces the build-locally-then-FTP-upload path: the firmware writes and
/// formats the image in place, so nothing crosses the network but the request.
async fn create_disk_native(
    host: &str,
    name: &str,
    disk_id: &str,
    disk_type: crate::ftp_ops::DiskCreateType,
    tracks: u32,
    dest: &str,
    password: Option<&str>,
) -> Result<String, String> {
    let kind = disk_kind_for(disk_type, tracks);
    // Match the FTP path's naming so a disk lands in the same place with the
    // same name whichever route created it.
    let filename = format!("{}.{}", name.replace(' ', "_"), kind.extension());
    let path = format!("{}/{}", dest.trim_end_matches('/'), filename);

    let written = crate::api_315::create_disk_image(
        host,
        password,
        &path,
        kind,
        Some(&cbm_disk_name(name, disk_id)),
    )
    .await?;
    Ok(format!("Created {} ({} bytes)", filename, written))
}

/// Join a disk name and ID the way CBM DOS does, for the device's `diskname`.
///
/// `files:create_*` takes no separate ID argument, which looked at first like
/// the device simply could not set one — it writes two shifted spaces and the
/// dialog's ID field goes nowhere. It can: the firmware's `set_volume_name`
/// splits on a comma and puts what follows into the ID field, exactly as
/// `OPEN 15,8,15,"N0:NAME,ID"` does on a real drive. So the ID travels inside
/// the name.
///
/// Only the ID proper is passed. The dialog's field also carries a DOS type
/// ("01 2A"), which the firmware hardcodes per format — 2A for a 1541, 3D for a
/// 1581, 1H for a native partition — and which there is no way to override.
///
/// A comma already in the name would be read as this separator, so it is
/// dropped rather than left to silently redefine the ID.
fn cbm_disk_name(name: &str, disk_id: &str) -> String {
    let name = name.replace(',', "");
    match disk_id.split_whitespace().next().filter(|s| !s.is_empty()) {
        Some(id) => format!("{},{}", name, id),
        None => name,
    }
}

/// Whether a device filename looks like a drive ROM, for the right-click menu.
///
/// The firmware decides by size, not by name, so this only keeps the menu from
/// offering the action on every file — a wrongly-sized `.rom` is still refused
/// by the device, with a message that says so.
fn looks_like_drive_rom(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".rom") || lower.ends_with(".bin")
}

fn remote_basename(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(idx) => trimmed[idx + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// Display string for the favorites dropdown — just the device path. The
/// path tail already disambiguates collisions (two "Music" folders differ
/// in their prefix), so a "basename — path" prefix duplicated the tail.
fn remote_favorite_label(path: &str) -> String {
    if path.is_empty() {
        "/".to_string()
    } else {
        path.to_string()
    }
}

fn get_file_icon(name: &str) -> &'static str {
    crate::file_types::get_file_icon(name)
}

fn is_remote_text_file(name: &str) -> bool {
    crate::file_types::is_text_file(name)
}

fn is_remote_image_file(name: &str) -> bool {
    crate::file_types::is_image_file(name)
}

fn is_remote_pdf_file(name: &str) -> bool {
    crate::file_types::is_pdf_file(name)
}

impl crate::tab::TabController for RemoteBrowser {
    type Message = RemoteBrowserMessage;
    fn update(
        &mut self,
        message: RemoteBrowserMessage,
        ctx: crate::tab::TabContext,
    ) -> iced::Task<RemoteBrowserMessage> {
        self.update_impl(message, ctx.connection)
    }
}

#[cfg(test)]
mod disk_create_gate_tests {
    use super::*;

    #[test]
    fn native_disk_creation_needs_firmware_315() {
        let mut rb = RemoteBrowser::new();
        rb.set_device_firmware(Some("3.15".into()));
        assert!(rb.supports_native_disk_create());
        rb.set_device_firmware(Some("3.14".into()));
        assert!(
            !rb.supports_native_disk_create(),
            "3.14 has no files:create_*"
        );
        rb.set_device_firmware(Some("1.1.0".into()));
        assert!(!rb.supports_native_disk_create());
        rb.set_device_firmware(None);
        assert!(
            !rb.supports_native_disk_create(),
            "unknown firmware falls back to FTP"
        );
    }

    /// A C64 Ultimate reports a version below 3.15 and still formats disk
    /// images itself; what counts is the device's own answer.
    #[test]
    fn native_disk_creation_follows_the_probe_where_the_version_cannot_say() {
        use crate::device_caps::DeviceCaps;
        let mut rb = RemoteBrowser::new();
        rb.set_device_caps(DeviceCaps::from_firmware(Some("1.2.1")).with_probe_result(true));
        assert!(rb.supports_native_disk_create());
        rb.set_device_caps(DeviceCaps::from_firmware(Some("1.2.1")).with_probe_result(false));
        assert!(!rb.supports_native_disk_create());
    }
}

#[cfg(test)]
mod disk_kind_mapping_tests {
    use super::*;
    use crate::api_315::DiskKind;
    use crate::ftp_ops::DiskCreateType;

    /// A plain D64 must send no `tracks` at all — the firmware's own default is
    /// 35, and passing it explicitly would be the app deciding something it has
    /// no business deciding.
    #[test]
    fn a_plain_d64_sends_no_track_count() {
        assert_eq!(
            disk_kind_for(DiskCreateType::D64, 99),
            DiskKind::D64 { tracks: None },
            "the track count in hand is the DNP field and must not leak here"
        );
    }

    /// The 40-track choice carries its own count, independent of the DNP field.
    #[test]
    fn the_extended_d64_pins_forty_tracks() {
        assert_eq!(
            disk_kind_for(DiskCreateType::D64Ext40, 16),
            DiskKind::D64 { tracks: Some(40) }
        );
    }

    /// Only the DNP takes the dialog's track field.
    #[test]
    fn only_the_dnp_uses_the_track_field() {
        assert_eq!(
            disk_kind_for(DiskCreateType::Dnp, 32),
            DiskKind::Dnp { tracks: 32 }
        );
        assert_eq!(disk_kind_for(DiskCreateType::D71, 32), DiskKind::D71);
        assert_eq!(disk_kind_for(DiskCreateType::D81, 32), DiskKind::D81);
    }

    /// The extension the dialog previews has to match the one the request's
    /// path is built from, or the file lands under a name the preview never
    /// showed.
    #[test]
    fn preview_extension_matches_the_request() {
        for kind in DiskCreateType::ALL {
            assert_eq!(
                kind.extension(),
                disk_kind_for(kind, crate::ftp_ops::DNP_TRACKS_DEFAULT).extension(),
                "{kind:?} previews a different extension than it sends"
            );
        }
    }
}

#[cfg(test)]
mod drive_rom_menu_tests {
    use super::*;

    /// The menu entry is a shortcut, not a validator — it only has to avoid
    /// appearing on every file in the listing.
    #[test]
    fn rom_extensions_are_matched_case_insensitively() {
        for name in ["1541-ii.rom", "JIFFYDOS.ROM", "dolphin.BIN", "speeddos.bin"] {
            assert!(looks_like_drive_rom(name), "{name} should offer the action");
        }
        for name in [
            "game.d64",
            "demo.prg",
            "notes.txt",
            "rom",
            "bin",
            "romance.d81",
        ] {
            assert!(
                !looks_like_drive_rom(name),
                "{name} should not offer the action"
            );
        }
    }
}

#[cfg(test)]
mod cbm_disk_name_tests {
    use super::*;

    /// The device has no `id` argument, so the ID rides inside `diskname` the
    /// way CBM DOS has always taken it.
    #[test]
    fn the_id_travels_after_a_comma() {
        assert_eq!(cbm_disk_name("MYDISK", "01 2A"), "MYDISK,01");
        assert_eq!(cbm_disk_name("GAMES", "AB"), "GAMES,AB");
    }

    /// The dialog's field carries a DOS type as well, which the firmware fixes
    /// per format and will not take from us. Sending it would land it in the ID
    /// field, where it would read as the ID.
    #[test]
    fn the_dos_type_half_is_not_sent() {
        let joined = cbm_disk_name("MYDISK", "01 2A");
        assert!(!joined.contains("2A"), "got {joined:?}");
        assert_eq!(joined.matches(',').count(), 1);
    }

    /// No ID means no separator at all — a trailing comma would set a blank ID
    /// rather than leaving the firmware's own default.
    #[test]
    fn an_empty_id_leaves_the_name_alone() {
        assert_eq!(cbm_disk_name("MYDISK", ""), "MYDISK");
        assert_eq!(cbm_disk_name("MYDISK", "   "), "MYDISK");
    }

    /// A comma already in the name would be read as the separator and silently
    /// redefine the ID, so it cannot survive.
    #[test]
    fn a_comma_in_the_name_cannot_hijack_the_id() {
        assert_eq!(cbm_disk_name("MY,DISK", "01 2A"), "MYDISK,01");
        assert_eq!(cbm_disk_name("A,B,C", "ZZ"), "ABC,ZZ");
    }
}
