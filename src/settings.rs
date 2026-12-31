use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Stream control method for communicating with Ultimate64
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StreamControlMethod {
    /// Try REST API first, fall back to binary protocol (default)
    #[default]
    RestWithBinaryFallback,
    /// Try binary protocol first, fall back to REST API
    BinaryWithRestFallback,
    /// Use only REST API (no fallback)
    RestOnly,
    /// Use only binary protocol on port 64 (no fallback)
    BinaryOnly,
}

impl StreamControlMethod {
    pub const ALL: [StreamControlMethod; 4] = [
        StreamControlMethod::RestWithBinaryFallback,
        StreamControlMethod::BinaryWithRestFallback,
        StreamControlMethod::RestOnly,
        StreamControlMethod::BinaryOnly,
    ];
}

impl std::fmt::Display for StreamControlMethod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StreamControlMethod::RestWithBinaryFallback => write!(f, "REST API (binary fallback)"),
            StreamControlMethod::BinaryWithRestFallback => write!(f, "Binary (REST fallback)"),
            StreamControlMethod::RestOnly => write!(f, "REST API only"),
            StreamControlMethod::BinaryOnly => write!(f, "Binary protocol only"),
        }
    }
}

/// Colour theme for the whole UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemePreference {
    /// The original dark theme (default).
    #[default]
    Dark,
    /// Light background with dark text.
    Light,
    /// Follow the operating system's light/dark setting.
    System,
}

impl ThemePreference {
    pub const ALL: [ThemePreference; 3] = [
        ThemePreference::Dark,
        ThemePreference::Light,
        ThemePreference::System,
    ];
}

impl std::fmt::Display for ThemePreference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThemePreference::Dark => write!(f, "Dark"),
            ThemePreference::Light => write!(f, "Light"),
            ThemePreference::System => write!(f, "System"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub connection: ConnectionSettings,
    pub default_paths: DefaultPaths,
    pub preferences: Preferences,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionSettings {
    pub host: String,
    pub password: Option<String>,
    /// Stream control method for video/audio streaming
    #[serde(default)]
    pub stream_control_method: StreamControlMethod,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefaultPaths {
    pub disk_images: Option<PathBuf>,
    pub music_files: Option<PathBuf>,
    pub programs: Option<PathBuf>,
    /// Starting directory for the File Browser tab
    #[serde(default)]
    pub file_browser_start_dir: Option<PathBuf>,
    /// Starting directory for the Music Player tab
    #[serde(default)]
    pub music_player_start_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preferences {
    pub auto_mount_and_run: bool,
    pub default_mount_mode: String,
    pub show_hidden_files: bool,
    #[serde(default = "default_song_duration")]
    pub default_song_duration: u32, // Default duration for songs without known length (in seconds)
    #[serde(default = "default_font_size")]
    pub font_size: u32, // Base font size for UI elements
    /// Tab the user was on when they last closed the app. Restored at
    /// startup. `#[serde(default)]` keeps older settings.json files (which
    /// don't have this field) loading cleanly.
    #[serde(default)]
    pub last_active_tab: Option<crate::Tab>,
    /// Render the video stream via the GPU shader (true) or the compatibility
    /// image path (false). Defaults on; users on a no-GPU / tiny-skia fallback
    /// can turn it off.
    #[serde(default = "default_true")]
    pub use_gpu_video_shader: bool,
    /// How often the gamepad is sampled and any change pushed to the device,
    /// in hertz.
    ///
    /// Tunable because the right value depends on the network rather than on
    /// the app: each change costs one HTTP request, and the device's server
    /// handles a single connection at a time. A high rate gives the lowest
    /// input latency but is the first thing to suffer on a congested or
    /// wireless link; dropping it trades responsiveness for a stream of
    /// requests the device can keep up with.
    #[serde(default = "default_gamepad_poll_hz")]
    pub gamepad_poll_hz: u32,
    /// Device folders (SD/USB FTP paths) whose subfolders are treated as
    /// games in Game Mode. Each subfolder under a root is one game; its
    /// smart-picked cover is its box art. `#[serde(default)]` keeps older
    /// settings loading.
    #[serde(default)]
    pub game_library_roots: Vec<String>,
    /// Custom VICE `.vpl` palette for the video viewer; `None` uses the
    /// built-in VIC-II colours. If the file is gone at startup the default is
    /// used (the path is kept so it works again once the file is back).
    #[serde(default)]
    pub video_palette_path: Option<PathBuf>,
    /// Built-in palette id (see `palette::BUILTINS`), used when no custom
    /// file is set. `None` = the default palette.
    #[serde(default)]
    pub video_palette_builtin: Option<String>,
    /// Use the palette the device reports on the video stream (firmware 3.16)
    /// instead of the one chosen above.
    #[serde(default)]
    pub video_palette_follow_device: bool,
    /// UI colour theme. `#[serde(default)]` keeps older settings (which
    /// predate the light theme) on the dark theme they always had.
    #[serde(default)]
    pub theme: ThemePreference,
}

fn default_true() -> bool {
    true
}

fn default_font_size() -> u32 {
    12
}

/// Matches the old fixed 16 ms tick, so existing users see no change.
fn default_gamepad_poll_hz() -> u32 {
    60
}

fn default_song_duration() -> u32 {
    180 // 3 minutes default
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            connection: ConnectionSettings {
                host: String::new(), // Empty by default - user must configure
                password: None,
                stream_control_method: StreamControlMethod::default(),
            },
            default_paths: DefaultPaths {
                disk_images: None,
                music_files: None,
                programs: None,
                file_browser_start_dir: None,
                music_player_start_dir: None,
            },
            preferences: Preferences {
                auto_mount_and_run: false,
                default_mount_mode: String::from("readwrite"),
                show_hidden_files: false,
                default_song_duration: 180, // 3 minutes
                font_size: 12,
                last_active_tab: None,
                use_gpu_video_shader: true,
                gamepad_poll_hz: default_gamepad_poll_hz(),
                game_library_roots: Vec::new(),
                video_palette_path: None,
                video_palette_builtin: None,
                video_palette_follow_device: false,
                theme: ThemePreference::default(),
            },
        }
    }
}

impl AppSettings {
    fn config_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
        let config_dir = dirs::config_dir()
            .ok_or("Could not determine config directory")?
            .join("ultimate64-manager");
        fs::create_dir_all(&config_dir)?;
        Ok(config_dir.join("settings.json"))
    }

    pub fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let config_file = Self::config_path()?;
        log::debug!("Loading settings from: {:?}", config_file);

        if config_file.exists() {
            let contents = fs::read_to_string(&config_file)?;
            let settings: AppSettings = serde_json::from_str(&contents)?;
            log::info!("Settings loaded successfully");
            Ok(settings)
        } else {
            log::info!("No settings file found, using defaults");
            Ok(Self::default())
        }
    }

    /// Persist the current settings to `settings.json`. Used after the user
    /// changes a remembered preference (e.g. tab selection) — callers
    /// generally ignore the result since a failed write is not worth
    /// interrupting the UI for.
    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        let config_file = Self::config_path()?;
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&config_file, json)?;
        log::debug!("Settings saved to: {:?}", config_file);
        Ok(())
    }
}
