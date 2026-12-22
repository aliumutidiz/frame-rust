//! Typed JSON IPC protocol and ViewModel serializers bridging the Rust backend
//! (`frame-scene`, `frame-desktop-host`, `WallpaperSupervisor`) and the WebView2 UI.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use frame_desktop_host::MonitorInfo;
use frame_scene::{
    AppRule, AppSettings, ComboOption, LibraryScanResult, MusicWallpaperConfig, NamedPlaylist,
    ProjectProperty, WallpaperLibraryEntry, WallpaperType, normalize_wallpaper_key,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::CatalogItem;
use crate::sources::{ExternalSourceQuery, ExternalWallpaperItem};
use crate::supervisor::SupervisorStatus;
use crate::updater::UpdateCheckResult;
use crate::window::WindowsAccentPalette;
use crate::workshop::WorkshopQuery;

/// Incoming JSON message sent from `app.js` via `window.ipc.postMessage(...)`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
pub enum UiRequest {
    /// Initial hydration request once the DOM has mounted.
    Bootstrap,
    /// Persist and apply the selected UI language immediately.
    SetLanguage {
        /// Language code (`"en"`, `"zh-CN"`, or `"tr"`).
        language: String,
    },
    /// Re-scan Steam Workshop, WE default presets, and custom directories.
    RefreshLibrary,
    /// Apply and optionally persist a wallpaper selection.
    ApplyWallpaper {
        /// Library path to launch.
        path: String,
        /// Display title for status display.
        title: Option<String>,
        /// Target monitor key (`"default"` or `\\.\DISPLAY1`).
        monitor_key: Option<String>,
        /// Persist this assignment into `settings.json`.
        save_default: Option<bool>,
    },
    /// Stop the running wallpaper worker.
    StopWallpaper,
    /// Toggle manual pause/resume.
    TogglePause,
    /// Toggle global audio mute.
    ToggleMute,
    /// Reload the active wallpaper cleanly.
    ReloadWallpaper,
    /// Save per-wallpaper `project.json` property overrides (and reload if active).
    SaveWallpaperProperties {
        /// Wallpaper directory path.
        path: String,
        /// Overridden key -> WE value map.
        overrides: BTreeMap<String, Value>,
        /// Immediately reload if this wallpaper is currently running.
        apply_now: Option<bool>,
    },
    /// Reset per-wallpaper property overrides back to `project.json` defaults.
    ResetWallpaperProperties {
        /// Wallpaper directory path.
        path: String,
        /// Immediately reload if this wallpaper is currently running.
        apply_now: Option<bool>,
    },
    /// Save per-wallpaper audio mute and optional volume override (and reload if active).
    SaveWallpaperAudio {
        /// Wallpaper directory or file path.
        path: String,
        /// Mute this wallpaper's music/audio independently of global mute.
        muted: bool,
        /// Optional per-wallpaper volume (`0..=100`); `None` uses global `master_volume`.
        volume: Option<u8>,
        /// Immediately reload if this wallpaper is currently running.
        apply_now: Option<bool>,
    },
    /// Save per-wallpaper display alignment (`cover|contain|stretch|center`), playback speed
    /// (`0.25..=2.0`), and optional color/tone adjustments (#11).
    SaveWallpaperDisplay {
        /// Wallpaper directory or file path.
        path: String,
        /// Framing mode (`"cover"`, `"contain"`, `"stretch"`, `"center"`).
        alignment: String,
        /// Playback / animation speed multiplier (`0.25..=2.0`).
        playback_speed: f32,
        /// Color saturation multiplier (`0.0..=2.0`, default `1.0`).
        #[serde(default)]
        saturation: Option<f32>,
        /// Hue rotation in degrees (`-180.0..=180.0`, default `0.0`).
        #[serde(default)]
        hue: Option<f32>,
        /// Brightness multiplier (`0.0..=2.0`, default `1.0`).
        #[serde(default)]
        brightness: Option<f32>,
        /// Contrast multiplier (`0.0..=2.0`, default `1.0`).
        #[serde(default)]
        contrast: Option<f32>,
        /// Gamma exponent (`0.25..=2.5`, default `1.0`).
        #[serde(default)]
        gamma: Option<f32>,
        /// Immediately reload if this wallpaper is currently running.
        apply_now: Option<bool>,
    },
    /// Switch multi-monitor layout mode (`"per_monitor"`, `"clone"`, or `"span"`).
    SetDisplayMode {
        /// Target display layout mode.
        mode: String,
    },
    /// Persist global default monitor scope (`"default"` for All Displays, or e.g. `\\.\DISPLAY1`).
    SetDefaultMonitor {
        /// Target monitor scope key.
        monitor_key: String,
    },
    /// Persist per-application foreground rules (`Pause`, `KeepRunning`, `Mute`).
    SaveAppRules {
        /// Complete list of per-app rules.
        rules: Vec<AppRule>,
    },
    /// Persist named custom playlists and active playlist selection.
    SavePlaylists {
        /// All user-defined named playlists.
        playlists: Vec<NamedPlaylist>,
        /// Currently selected active playlist ID (`None` = All / Favorites).
        #[serde(default)]
        active_playlist_id: Option<String>,
    },
    /// Advance to the next wallpaper in the active playlist or library immediately.
    NextWallpaper,
    /// Safely delete a downloaded external or catalog wallpaper from `%LOCALAPPDATA%\frame-rust\{downloads,catalog}\`.
    DeleteDownloadedWallpaper {
        /// Managed wallpaper directory path on disk.
        path: String,
    },
    /// Import one or more files or folders dropped onto the `frame-ui` window via Drag & Drop.
    ImportDroppedPaths {
        /// Absolute Windows paths dropped by the user.
        paths: Vec<String>,
    },
    /// Update global `AppSettings` and reload active wallpaper if needed.
    SaveSettings {
        /// Quality preset identifier (`"low"`, `"medium"`, `"high"`, `"ultra"`, or `"custom"`).
        #[serde(default)]
        quality_preset: Option<String>,
        /// Target FPS (`1..=240`).
        target_fps: u32,
        /// Off-screen render resolution scale percentage (`50`, `75`, or `100`).
        #[serde(default)]
        render_scale_percent: Option<u8>,
        /// Particle density percentage (`25..=100`).
        #[serde(default)]
        particle_density_percent: Option<u8>,
        /// Enable scene post-processing bloom.
        #[serde(default)]
        bloom_enabled: Option<bool>,
        /// Real-time 3D shadow map quality (`"off"`, `"medium"`, `"high"`).
        #[serde(default)]
        shadow_quality: Option<String>,
        /// Enable planar 3D reflections.
        #[serde(default)]
        reflections_enabled: Option<bool>,
        /// Enable half-res 3D SSAO.
        #[serde(default)]
        ssao_enabled: Option<bool>,
        /// Master volume (`0..=100`).
        master_volume: u8,
        /// Global mute flag.
        muted: bool,
        /// Pause on fullscreen apps.
        pause_on_fullscreen: bool,
        /// Pause on maximized windows.
        pause_on_maximized: bool,
        /// Pause on Windows Battery Saver.
        pause_on_battery_saver: bool,
        /// Pause whenever running on laptop battery power.
        #[serde(default)]
        pause_on_battery: Option<bool>,
        /// Unload scene GPU textures and swapchains while paused to free VRAM (#27).
        #[serde(default)]
        pause_free_memory: Option<bool>,
        /// Automatically mute wallpaper audio when another application plays audio.
        #[serde(default)]
        mute_on_other_audio: Option<bool>,
        /// Multi-monitor layout mode (`"per_monitor"`, `"clone"`, or `"span"`).
        #[serde(default)]
        display_mode: Option<String>,
        /// Persistent default target monitor scope (`"default"` or e.g. `\\.\DISPLAY1`).
        #[serde(default)]
        default_monitor: Option<String>,
        /// Enable system-wide global hotkeys (`Ctrl+Alt+P/M/N`).
        #[serde(default)]
        global_hotkeys_enabled: Option<bool>,
        /// Prefer discrete/high-performance GPU.
        high_perf_gpu: bool,
        /// Close window to system tray instead of exiting (`default: true`).
        close_to_tray: Option<bool>,
        /// Start `frame-ui --minimized` automatically when signing into Windows.
        start_with_windows: Option<bool>,
        /// Match static Windows desktop wallpaper to a still of the active live wallpaper (#57).
        #[serde(default)]
        sync_windows_wallpaper: Option<bool>,
        /// Match Windows lock screen image to a still of the active live wallpaper (#57).
        #[serde(default)]
        sync_windows_lockscreen: Option<bool>,
        /// Automatically check GitHub Releases for updates on startup.
        #[serde(default)]
        check_for_updates: Option<bool>,
        /// Playlist auto-rotation interval in minutes (`0` = disabled).
        playlist_interval_minutes: Option<u32>,
        /// Rotate only through Favorite wallpapers.
        playlist_favorites_only: Option<bool>,
        /// Shuffle playlist rotation order.
        playlist_shuffle: Option<bool>,
        /// UI language code (`"en"`, `"zh-CN"`, or `"tr"`).
        #[serde(default)]
        language: Option<String>,
        /// Optional manual WE `assets/` path override.
        we_assets_override: Option<String>,
        /// Extra custom library directories.
        extra_library_dirs: Vec<String>,
    },
    /// Persist choices from the first-run onboarding wizard and mark onboarding complete.
    CompleteOnboarding {
        /// Quality preset identifier (`"low"`, `"medium"`, `"high"`, `"ultra"`, or `"custom"`).
        #[serde(default)]
        quality_preset: Option<String>,
        /// Target FPS (`1..=240`).
        #[serde(default)]
        target_fps: Option<u32>,
        /// Off-screen render resolution scale percentage (`50`, `75`, or `100`).
        #[serde(default)]
        render_scale_percent: Option<u8>,
        /// Particle density percentage (`25..=100`).
        #[serde(default)]
        particle_density_percent: Option<u8>,
        /// Enable scene post-processing bloom.
        #[serde(default)]
        bloom_enabled: Option<bool>,
        /// Real-time 3D shadow map quality (`"off"`, `"medium"`, `"high"`).
        #[serde(default)]
        shadow_quality: Option<String>,
        /// Enable planar 3D reflections.
        #[serde(default)]
        reflections_enabled: Option<bool>,
        /// Enable half-res 3D SSAO.
        #[serde(default)]
        ssao_enabled: Option<bool>,
        /// Pause on fullscreen apps.
        #[serde(default)]
        pause_on_fullscreen: Option<bool>,
        /// Pause on maximized windows.
        #[serde(default)]
        pause_on_maximized: Option<bool>,
        /// Pause on Windows Battery Saver.
        #[serde(default)]
        pause_on_battery_saver: Option<bool>,
        /// Prefer discrete/high-performance GPU.
        #[serde(default)]
        high_perf_gpu: Option<bool>,
        /// Close window to system tray instead of exiting.
        #[serde(default)]
        close_to_tray: Option<bool>,
        /// Start `frame-ui --minimized` automatically when signing into Windows.
        #[serde(default)]
        start_with_windows: Option<bool>,
        /// Match static Windows desktop wallpaper to a still of the active live wallpaper.
        #[serde(default)]
        sync_windows_wallpaper: Option<bool>,
        /// Match Windows lock screen image to a still of the active live wallpaper.
        #[serde(default)]
        sync_windows_lockscreen: Option<bool>,
    },
    /// Immediately toggle Windows startup (`HKCU\...\Run`) and persist `start_with_windows`.
    SetAutostart {
        /// Desired auto-start state.
        enabled: bool,
    },
    /// Apply and persist the Windows screen saver options.
    SetScreensaver {
        /// Whether frame-rust is the Windows screen saver.
        enabled: bool,
        /// Idle minutes before it starts.
        timeout_minutes: u32,
        /// Wallpaper path; `None` or empty uses the desktop's wallpaper.
        #[serde(default)]
        wallpaper_path: Option<String>,
        /// Keep it silent.
        muted: bool,
    },
    /// Start the screen saver immediately with this wallpaper, without saving the choice.
    PreviewScreensaver {
        /// Wallpaper file or folder.
        path: String,
    },
    /// Permanently dismiss the Steam Workshop first-visit informational banner.
    DismissWorkshopNotice,
    /// Fetch a page of wallpapers from a keyless external free provider (`wallhaven`, `nasa`, `wikimedia`).
    FetchExternalSource {
        /// Provider, search, sort, resolution, filter, and page parameters.
        query: ExternalSourceQuery,
    },
    /// Download (and optionally apply) a wallpaper from a keyless external free provider.
    DownloadExternalWallpaper {
        /// Selected item metadata.
        item: ExternalWallpaperItem,
        /// Immediately apply on the desktop after download completes.
        #[serde(default)]
        apply: bool,
    },
    /// Toggle a wallpaper's favorite flag (`★`).
    ToggleFavorite {
        /// Wallpaper folder path.
        path: String,
    },
    /// Open native Windows Folder Picker dialog (`IFileOpenDialog`) for Settings paths.
    BrowseFolder {
        /// `"weAssets"` or `"extraDir"`.
        target: String,
    },
    /// Open native Windows File Picker to import an external video, image, web, app, or scene file.
    ImportWallpaperFile,
    /// Open native Windows Folder Picker to import a local wallpaper project folder.
    ImportWallpaperFolder,
    /// Remove a previously imported external wallpaper from the library.
    RemoveImported {
        /// Imported wallpaper file or folder path.
        path: String,
    },
    /// Fetch a page of Wallpaper Engine items from the public Steam Workshop catalog.
    FetchWorkshop {
        /// Sort, search, tag, and page query.
        query: WorkshopQuery,
    },
    /// Open a Steam Workshop item page directly in the user's Steam client (`steam://`).
    OpenSteamWorkshop {
        /// Steam Workshop `publishedfileid`.
        id: String,
    },
    /// Open a Steam Workshop item page in the default web browser (`steamcommunity.com`).
    OpenSteamWorkshopBrowser {
        /// Steam Workshop `publishedfileid`.
        id: String,
    },
    /// Install (and optionally immediately apply) a Free Open Catalog wallpaper by slug ID.
    InstallCatalogItem {
        /// Free Catalog slug ID (e.g. `"aurora-borealis"`).
        id: String,
        /// Immediately apply on the desktop after installing.
        #[serde(default)]
        apply: bool,
    },
    /// Manually trigger a GitHub Releases update check.
    CheckForUpdates,
    /// Download and launch a newer `.msi` installer (or open the release page).
    InstallUpdate {
        /// Direct GitHub `.msi` download URL, if available.
        #[serde(default)]
        msi_url: Option<String>,
        /// Suggested `.msi` filename.
        #[serde(default)]
        msi_name: Option<String>,
        /// Fallback GitHub release HTML URL.
        #[serde(default)]
        release_url: Option<String>,
    },
    /// Open a validated `https://` or `steam://` URL in the OS handler.
    OpenExternalUrl {
        /// Target URL.
        url: String,
    },
    /// Open the `%LOCALAPPDATA%\frame-rust\logs` diagnostics directory in File Explorer.
    OpenLogsFolder,
    /// Check external `yt-dlp` (and optional `ffmpeg`) availability.
    CheckYtdlp,
    /// Fetch metadata preview for a validated YouTube video URL via external `yt-dlp`.
    ProbeYouTubeUrl {
        /// User-pasted YouTube URL.
        url: String,
    },
    /// Download a YouTube video via external `yt-dlp` into the managed downloads folder.
    DownloadYouTubeWallpaper {
        /// User-pasted YouTube URL.
        url: String,
        /// Target resolution tier (`"720p"`, `"1080p"`, `"1440p"`, or `"4K"`).
        quality: String,
        /// Download with audio (`false` by default for silent wallpapers).
        #[serde(default)]
        include_audio: bool,
        /// Immediately apply on the desktop once imported.
        #[serde(default = "default_true_ipc")]
        apply: bool,
    },
    /// Save a zero-disk direct-stream YouTube entry (works for long videos and livestreams).
    AddYouTubeStream {
        /// User-pasted YouTube URL.
        url: String,
        /// Target resolution tier (`"720p"`, `"1080p"`, `"1440p"`, or `"4K"`).
        quality: String,
        /// Include audio (`false` by default for silent wallpapers).
        #[serde(default)]
        include_audio: bool,
        /// Immediately apply on the desktop once saved.
        #[serde(default = "default_true_ipc")]
        apply: bool,
    },
    /// Cancel any in-flight YouTube probe or download task.
    CancelYouTubeTask,
    /// Save preferences for the built-in Now Playing / Music wallpaper (and hot-reload if active).
    SaveMusicSettings {
        /// Updated music wallpaper toggle configuration.
        music: UiMusicSettingsDto,
        /// Reload immediately if the Music wallpaper is currently running.
        #[serde(
            default = "default_true_ipc",
            rename = "applyIfActive",
            alias = "apply_if_active"
        )]
        apply_if_active: bool,
    },
    /// Create/refresh the managed Music wallpaper manifest and apply it to the target display.
    ApplyMusicWallpaper {
        /// Target monitor key (`"default"` or `\\.\DISPLAY1`).
        #[serde(default, rename = "monitorKey", alias = "monitor_key")]
        monitor_key: Option<String>,
        /// Optional updated toggles saved before launch.
        #[serde(default)]
        music: Option<UiMusicSettingsDto>,
    },
    /// Open a folder in Windows Explorer (`explorer.exe`).
    OpenFolder {
        /// Folder path on disk.
        path: String,
    },
}

fn default_true_ipc() -> bool {
    true
}

/// Complete state payload pushed from Rust to `window.__frameReceiveState(...)`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiStateSnapshot {
    /// Scanned library items with sanitized property schemas & active overrides.
    pub library: Vec<UiWallpaperItem>,
    /// Roots scanned during library discovery.
    pub scanned_roots: Vec<String>,
    /// Live enumerated physical displays.
    pub monitors: Vec<UiMonitorItem>,
    /// Current global persistent settings.
    pub settings: UiSettingsDto,
    /// Live wallpaper worker playback state.
    pub status: SupervisorStatus,
    /// User's real Windows 10/11 system accent palette adapted for dark mode.
    pub accent: WindowsAccentPalette,
    /// Path to `settings.json` on disk.
    pub config_path: String,
    /// Compiled `frame-rust` semantic version (e.g. `"1.0.0"`).
    pub app_version: String,
    /// Whether a local Steam Wallpaper Engine installation/workshop folder was detected.
    pub we_installed: bool,
    /// Built-in 100% free MIT live wallpaper catalog entries.
    pub catalog: Vec<CatalogItem>,
    /// Latest auto-update check snapshot, if completed.
    pub update_info: Option<UpdateCheckResult>,
    /// Optional transient feedback banner message.
    pub toast: Option<UiToast>,
}

/// Short transient feedback notification for the UI status footer.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiToast {
    /// `"ok"`, `"info"`, or `"error"`.
    pub kind: String,
    /// Concise message text.
    pub message: String,
}

/// Serializable monitor card model for the Displays view and monitor selector.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiMonitorItem {
    /// Windows device name (e.g. `\\.\DISPLAY1`).
    pub device_name: String,
    /// Friendly monitor number label (`Display 1`).
    pub label: String,
    /// Primary display flag.
    pub is_primary: bool,
    /// Virtual desktop left X coordinate.
    pub x: i32,
    /// Virtual desktop top Y coordinate.
    pub y: i32,
    /// Physical width in pixels.
    pub width: u32,
    /// Physical height in pixels.
    pub height: u32,
    /// Per-monitor DPI scale percentage (e.g. `100`, `125`, `150`).
    pub dpi_percent: u32,
    /// Assigned wallpaper path for this display (if configured).
    pub assigned_path: Option<String>,
}

/// Serializable wallpaper entry exposed to the Installed grid and Inspector.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiWallpaperItem {
    /// Stable preview/list key (`wp_<idx>`).
    pub key: String,
    /// Workshop ID or preset folder slug.
    pub id: String,
    /// Display title.
    pub title: String,
    /// `"Scene"`, `"Video"`, `"Web"`, `"Application"`, or `"Unknown"`.
    pub wallpaper_type: String,
    /// `"Workshop"`, `"WE Preset"`, or `"Custom"`.
    pub source: String,
    /// On-disk wallpaper directory path.
    pub path: String,
    /// Normalized lowercase path key for matching assignments.
    pub norm_key: String,
    /// Custom-protocol URL for full-res / animated `preview.gif` / `preview.jpg`, if available.
    pub preview_url: Option<String>,
    /// Custom-protocol URL for cached static JPEG grid thumbnail (`?mode=thumb`).
    pub preview_thumb_url: Option<String>,
    /// Whether the underlying preview file is animated (e.g. `.gif`, `.webp`), enabling hover-only playback.
    pub preview_is_animated: bool,
    /// Whether this wallpaper supports audio reactivity.
    pub audio_reactive: bool,
    /// Whether this wallpaper supports media/SMTC integration.
    pub media_integration: bool,
    /// Whether this wallpaper is pinned to Favorites.
    pub is_favorite: bool,
    /// Whether this wallpaper was manually imported by the user (can be removed from library).
    pub is_imported: bool,
    /// Whether this wallpaper resides inside `%LOCALAPPDATA%\frame-rust\{downloads,catalog}\`
    /// and can be safely deleted from disk.
    pub is_deletable: bool,
    /// Wallpaper `project.json` tags (e.g. `Anime`, `Landscape`, `Relaxing`).
    pub tags: Vec<String>,
    /// Content rating from `project.json` (`Everyone`, `Questionable`, `Mature`).
    pub content_rating: Option<String>,
    /// Content rating or description text if present.
    pub description: Option<String>,
    /// Ordered `project.json` user property definitions.
    pub properties: Vec<UiPropertyItem>,
    /// Saved overrides for this wallpaper (`key -> WE value`).
    pub overrides: BTreeMap<String, Value>,
    /// Per-wallpaper playback audio mute flag (independent of global mute).
    pub audio_muted: bool,
    /// Optional per-wallpaper volume (`0..=100`); `None` inherits global `master_volume`.
    pub audio_volume: Option<u8>,
    /// Per-wallpaper display alignment (`"cover"`, `"contain"`, `"stretch"`, `"center"`).
    pub alignment: String,
    /// Per-wallpaper playback/animation speed multiplier (`0.25..=2.0`).
    pub playback_speed: f32,
    /// Per-wallpaper color saturation multiplier (`0.0..=2.0`, default `1.0`).
    pub saturation: f32,
    /// Per-wallpaper hue shift in degrees (`-180.0..=180.0`, default `0.0`).
    pub hue: f32,
    /// Per-wallpaper brightness multiplier (`0.0..=2.0`, default `1.0`).
    pub brightness: f32,
    /// Per-wallpaper contrast multiplier (`0.0..=2.0`, default `1.0`).
    pub contrast: f32,
    /// Per-wallpaper gamma exponent (`0.25..=2.5`, default `1.0`).
    pub gamma: f32,
}

/// Serializable property control definition for the Inspector panel.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPropertyItem {
    /// Property key in `project.json`.
    pub key: String,
    /// Sanitized plain-text label.
    pub label: String,
    /// Control kind (`bool`, `slider`, `color`, `combo`, `textinput`, `text`, etc.).
    pub prop_type: String,
    /// Sort order from `project.json`.
    pub order: i32,
    /// Default value from `project.json`.
    pub default_value: Value,
    /// Minimum value for sliders.
    pub min: Option<f64>,
    /// Maximum value for sliders.
    pub max: Option<f64>,
    /// Step precision for sliders.
    pub step: Option<f64>,
    /// Options for `combo` dropdowns.
    pub options: Vec<UiComboOption>,
}

/// Option entry inside a `combo` property control.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiComboOption {
    /// Display text.
    pub label: String,
    /// Value string or JSON value.
    pub value: Value,
}

/// Serializable toggle configuration for the built-in native Music wallpaper.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct UiMusicSettingsDto {
    /// OS media session filter: `"all"`, `"spotify"`, or `"apple_music"`.
    pub source_filter: String,
    /// Enable live WASAPI loopback FFT visualizer (`false` disables audio capture entirely).
    pub visualizer_enabled: bool,
    /// Visualizer style: `"bars"`, `"mirror"`, or `"wave"`.
    pub visualizer_style: String,
    /// Backdrop style: `"blur"`, `"gradient"`, or `"minimal"`.
    pub backdrop_style: String,
    /// Render the SMTC album cover card.
    pub show_album_art: bool,
    /// Render track title, artist, and source badge.
    pub show_track_info: bool,
    /// Render timeline progress bar and timestamps.
    pub show_progress: bool,
    /// Ignore web browser sessions (e.g. Brave / Chrome YouTube) when `source_filter == "all"`.
    pub exclude_browsers: bool,
    /// Render clickable Prev / Play-Pause / Next desktop controls.
    pub show_controls: bool,
}

impl Default for UiMusicSettingsDto {
    fn default() -> Self {
        Self::from(&MusicWallpaperConfig::default())
    }
}

impl From<&MusicWallpaperConfig> for UiMusicSettingsDto {
    fn from(m: &MusicWallpaperConfig) -> Self {
        Self {
            source_filter: m.source_filter.clone(),
            visualizer_enabled: m.visualizer_enabled,
            visualizer_style: m.visualizer_style.clone(),
            backdrop_style: m.backdrop_style.clone(),
            show_album_art: m.show_album_art,
            show_track_info: m.show_track_info,
            show_progress: m.show_progress,
            exclude_browsers: m.exclude_browsers,
            show_controls: m.show_controls,
        }
    }
}

impl UiMusicSettingsDto {
    /// Converts this UI payload into a sanitized [`MusicWallpaperConfig`].
    #[must_use]
    pub fn to_config(&self) -> MusicWallpaperConfig {
        let mut cfg = MusicWallpaperConfig {
            source_filter: self.source_filter.clone(),
            visualizer_enabled: self.visualizer_enabled,
            visualizer_style: self.visualizer_style.clone(),
            backdrop_style: self.backdrop_style.clone(),
            show_album_art: self.show_album_art,
            show_track_info: self.show_track_info,
            show_progress: self.show_progress,
            exclude_browsers: self.exclude_browsers,
            show_controls: self.show_controls,
        };
        cfg.sanitize();
        cfg
    }
}

/// Serializable settings model synchronized with `AppSettings`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSettingsDto {
    /// UI language code (`"en"`, `"zh-CN"`, or `"tr"`).
    pub language: String,
    /// Quality preset identifier (`"low"`, `"medium"`, `"high"`, `"ultra"`, or `"custom"`).
    pub quality_preset: String,
    /// Target FPS (`1..=240`).
    pub target_fps: u32,
    /// Off-screen render resolution scale percentage (`50`, `75`, or `100`).
    pub render_scale_percent: u8,
    /// Particle density / count percentage (`25..=100`).
    pub particle_density_percent: u8,
    /// Enable scene post-processing bloom.
    pub bloom_enabled: bool,
    /// Real-time 3D shadow map quality (`"off"`, `"medium"`, or `"high"`).
    pub shadow_quality: String,
    /// Enable planar 3D reflections.
    pub reflections_enabled: bool,
    /// Enable on-demand half-res 3D SSAO.
    pub ssao_enabled: bool,
    /// Master volume (`0..=100`).
    pub master_volume: u8,
    /// Global mute toggle.
    pub muted: bool,
    /// Pause on fullscreen app.
    pub pause_on_fullscreen: bool,
    /// Pause on maximized window.
    pub pause_on_maximized: bool,
    /// Pause on Windows Battery Saver.
    pub pause_on_battery_saver: bool,
    /// Pause whenever running on laptop battery power.
    pub pause_on_battery: bool,
    /// Unload scene GPU memory while paused ("Stop (free memory)").
    pub pause_free_memory: bool,
    /// Automatically mute wallpaper audio when another app is playing sound.
    pub mute_on_other_audio: bool,
    /// Multi-monitor layout mode (`"per_monitor"`, `"clone"`, `"span"`).
    pub display_mode: String,
    /// Persistent default target monitor scope (`"default"` or e.g. `\\.\DISPLAY1`).
    pub default_monitor: String,
    /// Enable system-wide global hotkeys (`Ctrl+Alt+P/M/N`).
    pub global_hotkeys_enabled: bool,
    /// Per-application foreground rules.
    pub app_rules: Vec<AppRule>,
    /// User-defined named playlists.
    pub playlists: Vec<NamedPlaylist>,
    /// Active named playlist ID (if selected).
    pub active_playlist_id: Option<String>,
    /// Prefer discrete/high-performance GPU.
    pub high_perf_gpu: bool,
    /// Minimize UI window to system tray on close (`X`).
    pub close_to_tray: bool,
    /// Launch minimized in tray when signing into Windows.
    pub start_with_windows: bool,
    /// Match static Windows desktop wallpaper to a still of the active live wallpaper (#57).
    pub sync_windows_wallpaper: bool,
    /// Match Windows lock screen image to a still of the active live wallpaper (#57).
    pub sync_windows_lockscreen: bool,
    /// Automatically check GitHub Releases for newer versions on startup.
    pub check_for_updates: bool,
    /// Whether the user has completed or skipped the first-run setup wizard.
    pub onboarding_completed: bool,
    /// Whether the user has dismissed the Steam Workshop first-visit info guide.
    pub workshop_notice_dismissed: bool,
    /// Automatic playlist rotation interval in minutes (`0` = Off).
    pub playlist_interval_minutes: u32,
    /// Rotate only Favorite wallpapers.
    pub playlist_favorites_only: bool,
    /// Randomize next playlist wallpaper.
    pub playlist_shuffle: bool,
    /// Optional WE `assets/` path override.
    pub we_assets_override: Option<String>,
    /// Custom library folder paths.
    pub extra_library_dirs: Vec<String>,
    /// Built-in Now Playing / Music wallpaper toggles.
    pub music: UiMusicSettingsDto,
    /// Windows screen saver options.
    pub screensaver: UiScreensaverDto,
}

/// Windows screen saver options shown in the wallpaper panel.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiScreensaverDto {
    /// Whether frame-rust is the Windows screen saver.
    pub enabled: bool,
    /// Idle minutes before it starts.
    pub timeout_minutes: u32,
    /// Chosen wallpaper path; `None` uses the desktop's wallpaper.
    pub wallpaper_path: Option<String>,
    /// Keep it silent.
    pub muted: bool,
}

impl From<&AppSettings> for UiSettingsDto {
    fn from(s: &AppSettings) -> Self {
        Self {
            language: s.language.clone(),
            quality_preset: s.quality_preset.clone(),
            target_fps: s.target_fps,
            render_scale_percent: s.render_scale_percent,
            particle_density_percent: s.particle_density_percent,
            bloom_enabled: s.bloom_enabled,
            shadow_quality: s.shadow_quality.clone(),
            reflections_enabled: s.reflections_enabled,
            ssao_enabled: s.ssao_enabled,
            master_volume: s.master_volume,
            muted: s.muted,
            pause_on_fullscreen: s.pause_on_fullscreen,
            pause_on_maximized: s.pause_on_maximized,
            pause_on_battery_saver: s.pause_on_battery_saver,
            pause_on_battery: s.pause_on_battery,
            pause_free_memory: s.pause_free_memory,
            mute_on_other_audio: s.mute_on_other_audio,
            display_mode: s.display_mode.clone(),
            default_monitor: s.resolved_default_monitor().to_string(),
            global_hotkeys_enabled: s.global_hotkeys_enabled,
            app_rules: s.app_rules.clone(),
            playlists: s.playlists.clone(),
            active_playlist_id: s.active_playlist_id.clone(),
            high_perf_gpu: s.high_perf_gpu,
            close_to_tray: s.close_to_tray,
            start_with_windows: s.start_with_windows,
            sync_windows_wallpaper: s.sync_windows_wallpaper,
            sync_windows_lockscreen: s.sync_windows_lockscreen,
            check_for_updates: s.check_for_updates,
            onboarding_completed: s.onboarding_completed,
            workshop_notice_dismissed: s.workshop_notice_dismissed,
            playlist_interval_minutes: s.playlist_interval_minutes,
            playlist_favorites_only: s.playlist_favorites_only,
            playlist_shuffle: s.playlist_shuffle,
            we_assets_override: s
                .we_assets_override
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            extra_library_dirs: s
                .extra_library_dirs
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            music: UiMusicSettingsDto::from(&s.music),
            screensaver: UiScreensaverDto {
                enabled: s.screensaver.enabled,
                timeout_minutes: s.screensaver.timeout_minutes,
                wallpaper_path: s
                    .screensaver
                    .wallpaper_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                muted: s.screensaver.muted,
            },
        }
    }
}

/// Builds the UI library items and preview allow-list map from a [`LibraryScanResult`]
/// plus any standalone user-imported external files/folders in [`AppSettings::imported_wallpapers`].
#[must_use]
pub fn build_library_items(
    scan: &LibraryScanResult,
    settings: &AppSettings,
) -> (Vec<UiWallpaperItem>, HashMap<String, PathBuf>) {
    let mut items = Vec::with_capacity(scan.entries.len() + settings.imported_wallpapers.len());
    let mut previews = HashMap::new();
    let mut seen_norm: std::collections::HashSet<String> = std::collections::HashSet::new();

    for entry in &scan.entries {
        let norm_key = normalize_wallpaper_key(&entry.dir);
        let key = stable_wallpaper_key(&norm_key);
        let fallback_video = (entry.preview_path.is_none()
            && entry.wallpaper_type == WallpaperType::Video
            && entry.entry_file.is_file()
            && crate::protocol::is_video_preview_path(&entry.entry_file))
        .then_some(entry.entry_file.as_path());
        let (preview_url, preview_thumb_url, preview_is_animated) =
            if let Some(p) = entry.preview_path.as_deref().or(fallback_video) {
                previews.insert(key.clone(), p.to_path_buf());
                let (full, thumb, anim) = format_preview_urls(&key, p);
                (Some(full), Some(thumb), anim)
            } else {
                (None, None, false)
            };
        let item = wallpaper_entry_to_ui(
            &key,
            entry,
            preview_url,
            preview_thumb_url,
            preview_is_animated,
            settings,
        );
        seen_norm.insert(item.norm_key.clone());
        items.push(item);
    }

    for imp in &settings.imported_wallpapers {
        if !imp.exists() {
            continue;
        }
        let norm_key = normalize_wallpaper_key(imp);
        if seen_norm.contains(&norm_key) {
            continue;
        }
        seen_norm.insert(norm_key.clone());
        let key = stable_wallpaper_key(&norm_key);
        if let Some(item) = imported_path_to_ui(&key, imp, &norm_key, &mut previews, settings) {
            items.push(item);
        }
    }

    (items, previews)
}

/// Formats cache-busted `(full_url, thumb_url, is_animated)` preview URLs using file length +
/// modified timestamp so unchanged thumbnails hit WebView2's immutable cache cleanly.
fn format_preview_urls(key: &str, path: &Path) -> (String, String, bool) {
    let stamp = std::fs::metadata(path).ok().map(|m| {
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        format!("{}_{}", m.len(), mtime)
    });
    let is_animated = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gif") || e.eq_ignore_ascii_case("webp"));
    match stamp {
        Some(v) => (
            format!("https://frameui.localhost/preview/{key}?v={v}"),
            format!("https://frameui.localhost/preview/{key}?mode=thumb&v={v}"),
            is_animated,
        ),
        None => (
            format!("https://frameui.localhost/preview/{key}"),
            format!("https://frameui.localhost/preview/{key}?mode=thumb"),
            is_animated,
        ),
    }
}

/// Deterministic 64-bit FNV-1a key derived from the normalized wallpaper path so adding or
/// reordering wallpapers never shifts keys or causes WebView2 to mix up cached thumbnails.
fn stable_wallpaper_key(norm_path: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in norm_path.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("wp_{hash:016x}")
}

fn imported_path_to_ui(
    key: &str,
    path: &Path,
    norm_key: &str,
    previews: &mut HashMap<String, PathBuf>,
    settings: &AppSettings,
) -> Option<UiWallpaperItem> {
    if path.is_dir() {
        let project = frame_scene::WallpaperProject::load_from_dir(path).ok();
        let title = project
            .as_ref()
            .map(|p| p.title.trim())
            .filter(|t| !t.is_empty())
            .map(str::to_string)
            .or_else(|| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "Imported Wallpaper".to_string());
        let wallpaper_type = project
            .as_ref()
            .map(|p| match p.wallpaper_type() {
                frame_scene::WallpaperType::Scene => "Scene",
                frame_scene::WallpaperType::Video => "Video",
                frame_scene::WallpaperType::Web => "Web",
                frame_scene::WallpaperType::Application => "Application",
                frame_scene::WallpaperType::Live2D => "Live2D",
                frame_scene::WallpaperType::Music => "Music",
                _ => "Scene",
            })
            .unwrap_or_else(|| {
                if path.join("index.html").is_file() {
                    "Web"
                } else if std::fs::read_dir(path).ok().is_some_and(|mut rd| {
                    rd.any(|e| {
                        e.ok()
                            .and_then(|e| e.file_name().to_str().map(str::to_ascii_lowercase))
                            .is_some_and(|n| n.ends_with(".model3.json"))
                    })
                }) {
                    "Live2D"
                } else {
                    "Scene"
                }
            })
            .to_string();
        let preview_path = project
            .as_ref()
            .and_then(|p| p.preview.as_deref())
            .map(|rel| path.join(rel))
            .filter(|p| p.is_file())
            .or_else(|| {
                ["preview.gif", "preview.jpg", "preview.png"]
                    .iter()
                    .map(|f| path.join(f))
                    .find(|p| p.is_file())
            })
            .or_else(|| {
                if wallpaper_type != "Video" {
                    return None;
                }
                project
                    .as_ref()
                    .and_then(|p| p.resolve_entry_path(path).ok())
                    .filter(|p| p.is_file() && crate::protocol::is_video_preview_path(p))
                    .or_else(|| {
                        std::fs::read_dir(path)
                            .ok()?
                            .flatten()
                            .map(|e| e.path())
                            .find(|p| p.is_file() && crate::protocol::is_video_preview_path(p))
                    })
            });
        let (preview_url, preview_thumb_url, preview_is_animated) = if let Some(p) = preview_path {
            previews.insert(key.to_string(), p.clone());
            let (full, thumb, anim) = format_preview_urls(key, &p);
            (Some(full), Some(thumb), anim)
        } else {
            (None, None, false)
        };
        let mut properties: Vec<UiPropertyItem> = project
            .as_ref()
            .map(|p| {
                p.general
                    .properties
                    .iter()
                    .filter_map(|(k, pr)| property_to_ui(k, pr))
                    .collect()
            })
            .unwrap_or_default();
        properties.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.key.cmp(&b.key)));

        let disp = settings
            .explicit_display_override_for_path(path)
            .unwrap_or_else(|| {
                let mut d = frame_scene::WallpaperDisplayOverride::default();
                if wallpaper_type == "Live2D" {
                    d.alignment = "contain".to_string();
                }
                d
            });
        return Some(UiWallpaperItem {
            key: key.to_string(),
            id: format!("local:{}", title.to_ascii_lowercase().replace(' ', "_")),
            title,
            wallpaper_type,
            source: "Imported".to_string(),
            path: path.to_string_lossy().into_owned(),
            norm_key: norm_key.to_string(),
            preview_url,
            preview_thumb_url,
            preview_is_animated,
            audio_reactive: project
                .as_ref()
                .is_some_and(|p| p.general.supportsaudioprocessing),
            media_integration: project
                .as_ref()
                .is_some_and(|p| p.general.supportsmultimedia),
            is_favorite: settings.is_favorite(path),
            is_imported: true,
            is_deletable: is_managed_deletable_path(path),
            tags: project.as_ref().map(|p| p.tags.clone()).unwrap_or_default(),
            content_rating: project.as_ref().and_then(|p| p.contentrating.clone()),
            description: None,
            properties,
            overrides: settings.property_overrides_for_path(path),
            audio_muted: settings.audio_override_for_path(path).muted,
            audio_volume: settings.audio_override_for_path(path).volume,
            alignment: disp.alignment,
            playback_speed: disp.playback_speed,
            saturation: disp.saturation,
            hue: disp.hue,
            brightness: disp.brightness,
            contrast: disp.contrast,
            gamma: disp.gamma,
        });
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_live2d = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".model3.json"));
    let (wallpaper_type, has_preview) = if is_live2d {
        ("Live2D", false)
    } else {
        match ext.as_str() {
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "wmv" => ("Video", true),
            "gif" | "png" | "jpg" | "jpeg" | "webp" | "bmp" => ("Video", true),
            "html" | "htm" => ("Web", false),
            "exe" => ("Application", false),
            "pkg" | "json" => ("Scene", false),
            _ => return None,
        }
    };
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Imported");
    let title = if is_live2d {
        raw_stem
            .strip_suffix(".model3")
            .or_else(|| raw_stem.strip_suffix(".MODEL3"))
            .unwrap_or(raw_stem)
            .to_string()
    } else {
        raw_stem.to_string()
    };
    let (preview_url, preview_thumb_url, preview_is_animated) = if has_preview {
        previews.insert(key.to_string(), path.to_path_buf());
        let (full, thumb, anim) = format_preview_urls(key, path);
        (Some(full), Some(thumb), anim)
    } else {
        (None, None, false)
    };

    let disp = settings
        .explicit_display_override_for_path(path)
        .unwrap_or_else(|| {
            let mut d = frame_scene::WallpaperDisplayOverride::default();
            if wallpaper_type == "Live2D" {
                d.alignment = "contain".to_string();
            }
            d
        });
    Some(UiWallpaperItem {
        key: key.to_string(),
        id: format!("file.{ext}"),
        title,
        wallpaper_type: wallpaper_type.to_string(),
        source: "Imported".to_string(),
        path: path.to_string_lossy().into_owned(),
        norm_key: norm_key.to_string(),
        preview_url,
        preview_thumb_url,
        preview_is_animated,
        audio_reactive: false,
        media_integration: false,
        is_favorite: settings.is_favorite(path),
        is_imported: true,
        is_deletable: is_managed_deletable_path(path),
        tags: Vec::new(),
        content_rating: Some("Everyone".to_string()),
        description: None,
        properties: Vec::new(),
        overrides: BTreeMap::new(),
        audio_muted: settings.audio_override_for_path(path).muted,
        audio_volume: settings.audio_override_for_path(path).volume,
        alignment: disp.alignment,
        playback_speed: disp.playback_speed,
        saturation: disp.saturation,
        hue: disp.hue,
        brightness: disp.brightness,
        contrast: disp.contrast,
        gamma: disp.gamma,
    })
}

fn wallpaper_entry_to_ui(
    key: &str,
    entry: &WallpaperLibraryEntry,
    preview_url: Option<String>,
    preview_thumb_url: Option<String>,
    preview_is_animated: bool,
    settings: &AppSettings,
) -> UiWallpaperItem {
    let mut properties: Vec<UiPropertyItem> = entry
        .project
        .general
        .properties
        .iter()
        .filter_map(|(prop_key, prop)| property_to_ui(prop_key, prop))
        .collect();
    properties.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.key.cmp(&b.key)));

    let overrides = settings.property_overrides_for_path(&entry.dir);
    let audio_ov = settings.audio_override_for_path(&entry.dir);
    let disp = settings
        .explicit_display_override_for_path(&entry.dir)
        .unwrap_or_else(|| {
            let mut d = frame_scene::WallpaperDisplayOverride::default();
            if entry.wallpaper_type == frame_scene::WallpaperType::Live2D {
                d.alignment = "contain".to_string();
            }
            d
        });
    let description = entry
        .project
        .description
        .as_deref()
        .map(strip_html_tags)
        .filter(|s| !s.is_empty());

    UiWallpaperItem {
        key: key.to_string(),
        id: entry.id.clone(),
        title: entry.title.clone(),
        wallpaper_type: entry.type_label().to_string(),
        source: entry.source.label().to_string(),
        path: entry.dir.to_string_lossy().into_owned(),
        norm_key: normalize_wallpaper_key(&entry.dir),
        preview_url,
        preview_thumb_url,
        preview_is_animated,
        audio_reactive: entry.project.general.supportsaudioprocessing,
        media_integration: entry.project.general.supportsmultimedia,
        is_favorite: settings.is_favorite(&entry.dir),
        is_imported: false,
        is_deletable: is_managed_deletable_path(&entry.dir),
        tags: entry.project.tags.clone(),
        content_rating: entry.project.contentrating.clone(),
        description,
        properties,
        overrides,
        audio_muted: audio_ov.muted,
        audio_volume: audio_ov.volume,
        alignment: disp.alignment,
        playback_speed: disp.playback_speed,
        saturation: disp.saturation,
        hue: disp.hue,
        brightness: disp.brightness,
        contrast: disp.contrast,
        gamma: disp.gamma,
    }
}

/// Returns `true` strictly when `path` is a child inside `frame-rust`'s own managed
/// `%LOCALAPPDATA%\frame-rust\downloads\` or `%LOCALAPPDATA%\frame-rust\catalog\` directories,
/// or a Workshop item in a copy kept outside Steam (see [`is_standalone_workshop_copy`]).
#[must_use]
pub fn is_managed_deletable_path(path: &Path) -> bool {
    let Ok(canon_target) = std::fs::canonicalize(path) else {
        return false;
    };
    let managed_roots = [
        crate::sources::external_downloads_dir(),
        crate::catalog::catalog_install_root(),
    ];
    for root in managed_roots {
        if let Ok(canon_root) = std::fs::canonicalize(&root)
            && canon_target != canon_root
            && canon_target.starts_with(&canon_root)
        {
            return true;
        }
    }
    is_standalone_workshop_copy(&canon_target)
}

/// Returns `true` for `<root>/steamapps/workshop/content/431960/<id>` when `<root>` is a copy the
/// user keeps outside Steam. Folders of a real Steam library are never deletable: Steam owns them
/// and would download the item again.
fn is_standalone_workshop_copy(canon_target: &Path) -> bool {
    let is_item = canon_target
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let Some(content) = canon_target.parent().filter(|_| is_item) else {
        return false;
    };
    if !content.ends_with(Path::new("steamapps/workshop/content/431960")) {
        return false;
    }
    let Some(steamapps) = content.ancestors().nth(3) else {
        return false;
    };
    let steam_markers = [
        steamapps.join("workshop").join("appworkshop_431960.acf"),
        steamapps.join("libraryfolders.vdf"),
        steamapps.join("..").join("libraryfolder.vdf"),
    ];
    !steam_markers.iter().any(|marker| marker.exists())
}

fn property_to_ui(key: &str, prop: &ProjectProperty) -> Option<UiPropertyItem> {
    let raw_type = if prop.property_type.trim().is_empty() {
        "text".to_string()
    } else {
        prop.property_type.trim().to_ascii_lowercase()
    };
    // Skip internal file/directory/scenetexture properties not directly editable via inline widgets.
    if matches!(raw_type.as_str(), "file" | "directory" | "scenetexture") {
        return None;
    }
    let stripped = strip_html_tags(&prop.text);
    let label = if stripped.is_empty() {
        key.to_string()
    } else {
        stripped
    };

    let step = if raw_type == "slider" {
        let range = prop.max.unwrap_or(100.0) - prop.min.unwrap_or(0.0);
        if range <= 2.0 {
            Some(0.01)
        } else if range <= 20.0 {
            Some(0.1)
        } else {
            Some(1.0)
        }
    } else {
        None
    };

    let options: Vec<UiComboOption> = prop
        .options
        .iter()
        .map(|ComboOption { label, value }| UiComboOption {
            label: strip_html_tags(label),
            value: value.clone(),
        })
        .collect();

    let default_value = match raw_type.as_str() {
        "bool" => match &prop.value {
            Value::Bool(b) => Value::Bool(*b),
            Value::String(s) => Value::Bool(matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "true" | "1" | "yes" | "on"
            )),
            Value::Number(n) => Value::Bool(n.as_f64().is_some_and(|v| v != 0.0)),
            other => other.clone(),
        },
        "slider" => match &prop.value {
            Value::Number(_) => prop.value.clone(),
            Value::String(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
                .map_or_else(|| prop.value.clone(), Value::Number),
            other => other.clone(),
        },
        _ => prop.value.clone(),
    };

    Some(UiPropertyItem {
        key: key.to_string(),
        label,
        prop_type: raw_type,
        order: prop.order,
        default_value,
        min: prop.min,
        max: prop.max,
        step,
        options,
    })
}

/// Converts enumerated [`MonitorInfo`] structs into UI DTOs with saved assignments.
#[must_use]
pub fn build_monitor_items(monitors: &[MonitorInfo], settings: &AppSettings) -> Vec<UiMonitorItem> {
    monitors
        .iter()
        .enumerate()
        .map(|(idx, m)| {
            let assigned_path = settings
                .assignment_for_monitor(&m.device_name)
                .map(|a| a.wallpaper_path.to_string_lossy().into_owned());
            let dpi_percent = ((m.dpi_x as f32 / 96.0) * 100.0).round().max(50.0) as u32;
            let number = (idx + 1).to_string();
            UiMonitorItem {
                device_name: m.device_name.clone(),
                label: crate::i18n::tr_fmt(
                    &settings.language,
                    "monitor.displayName",
                    "Display {number}",
                    &[("number", number.as_str())],
                ),
                is_primary: m.is_primary,
                x: m.bounds.left,
                y: m.bounds.top,
                width: m.bounds.width(),
                height: m.bounds.height(),
                dpi_percent,
                assigned_path,
            }
        })
        .collect()
}

/// Strips inline HTML tags (`<h4>`, `<br>`, `<b>`, etc.) frequently embedded in WE `project.json` labels.
#[must_use]
pub fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            }
            '>' => {
                in_tag = false;
            }
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Converts a Wallpaper Engine normalized RGB string (`"0.18 0.55 1.0"`) to `#RRGGBB`.
#[must_use]
pub fn we_color_to_hex(raw: &str) -> Option<String> {
    let parts: Vec<f32> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    if parts.len() < 3 {
        return None;
    }
    let scale = if parts.iter().take(3).any(|&v| v > 1.01) {
        1.0
    } else {
        255.0
    };
    let r = (parts[0] * scale).round().clamp(0.0, 255.0) as u8;
    let g = (parts[1] * scale).round().clamp(0.0, 255.0) as u8;
    let b = (parts[2] * scale).round().clamp(0.0, 255.0) as u8;
    Some(format!("#{r:02x}{g:02x}{b:02x}"))
}

/// Converts a `#RRGGBB` hex string back into Wallpaper Engine's `"r g b"` (`0..1`) format.
#[must_use]
pub fn hex_to_we_color(hex: &str) -> Option<String> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()? as f32 / 255.0;
    let g = u8::from_str_radix(&h[2..4], 16).ok()? as f32 / 255.0;
    let b = u8::from_str_radix(&h[4..6], 16).ok()? as f32 / 255.0;
    Some(format!("{r:.5} {g:.5} {b:.5}"))
}

/// Validates that `path` is an existing directory before handing it to Windows Explorer.
#[must_use]
pub fn resolve_existing_dir(raw: &str) -> Option<PathBuf> {
    let p = Path::new(raw.trim());
    if p.is_dir() {
        Some(p.to_path_buf())
    } else if p.is_file() {
        p.parent().filter(|d| d.is_dir()).map(Path::to_path_buf)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_we_html_property_labels_cleanly() {
        assert_eq!(
            strip_html_tags("<h4><br>Audio Visualizer</h4>"),
            "Audio Visualizer"
        );
        assert_eq!(strip_html_tags("<b>Rain</b>  Intensity"), "Rain Intensity");
        assert_eq!(strip_html_tags("Plain Label"), "Plain Label");
    }

    #[test]
    fn round_trips_we_color_strings_and_hex() {
        assert_eq!(we_color_to_hex("1 0.5 0"), Some("#ff8000".to_string()));
        assert_eq!(we_color_to_hex("0, 0, 0"), Some("#000000".to_string()));
        assert_eq!(
            hex_to_we_color("#2d8cff"),
            Some("0.17647 0.54902 1.00000".to_string())
        );
        assert_eq!(
            we_color_to_hex(&hex_to_we_color("#2d8cff").unwrap()),
            Some("#2d8cff".to_string())
        );
    }

    #[test]
    fn deserializes_ui_ipc_requests() {
        let req: UiRequest = serde_json::from_str(
            r#"{"cmd":"applyWallpaper","path":"C:\\wp\\123","saveDefault":true}"#,
        )
        .unwrap();
        assert!(matches!(req, UiRequest::ApplyWallpaper { .. }));

        let req_mon: UiRequest =
            serde_json::from_str(r#"{"cmd":"setDefaultMonitor","monitor_key":"\\\\.\\DISPLAY1"}"#)
                .unwrap();
        assert!(matches!(req_mon, UiRequest::SetDefaultMonitor { .. }));

        let lang: UiRequest =
            serde_json::from_str(r#"{"cmd":"setLanguage","language":"zh-CN"}"#).unwrap();
        assert!(matches!(lang, UiRequest::SetLanguage { language } if language == "zh-CN"));

        let lang_tr: UiRequest =
            serde_json::from_str(r#"{"cmd":"setLanguage","language":"tr"}"#).unwrap();
        assert!(matches!(lang_tr, UiRequest::SetLanguage { language } if language == "tr"));

        let req2: UiRequest = serde_json::from_str(r#"{"cmd":"togglePause"}"#).unwrap();
        assert!(matches!(req2, UiRequest::TogglePause));

        let req3: UiRequest = serde_json::from_str(
            r#"{"cmd":"completeOnboarding","quality_preset":"medium","target_fps":24,"render_scale_percent":75,"particle_density_percent":75,"bloom_enabled":true,"shadow_quality":"medium","reflections_enabled":false,"ssao_enabled":false,"pause_on_fullscreen":true}"#,
        )
        .unwrap();
        assert!(matches!(req3, UiRequest::CompleteOnboarding { .. }));

        let req4: UiRequest = serde_json::from_str(r#"{"cmd":"dismissWorkshopNotice"}"#).unwrap();
        assert!(matches!(req4, UiRequest::DismissWorkshopNotice));

        let req_auto: UiRequest =
            serde_json::from_str(r#"{"cmd":"setAutostart","enabled":true}"#).unwrap();
        assert!(matches!(
            req_auto,
            UiRequest::SetAutostart { enabled: true }
        ));

        let req5: UiRequest = serde_json::from_str(
            r#"{"cmd":"fetchExternalSource","query":{"source":"wallhaven","search":"cyberpunk","sort":"toplist","resolution":"3840x2160","hideAnime":true,"page":1}}"#,
        )
        .unwrap();
        assert!(matches!(req5, UiRequest::FetchExternalSource { .. }));

        let req_music: UiRequest = serde_json::from_str(
            r#"{"cmd":"saveMusicSettings","music":{"sourceFilter":"spotify","visualizerEnabled":false,"visualizerStyle":"wave","backdropStyle":"minimal","showAlbumArt":true,"showTrackInfo":true,"showProgress":false},"applyIfActive":false}"#,
        )
        .unwrap();
        assert!(matches!(
            req_music,
            UiRequest::SaveMusicSettings {
                apply_if_active: false,
                ref music,
            } if music.source_filter == "spotify" && !music.visualizer_enabled
        ));

        let req_apply_music: UiRequest =
            serde_json::from_str(r#"{"cmd":"applyMusicWallpaper","monitorKey":"\\\\.\\DISPLAY2"}"#)
                .unwrap();
        assert!(matches!(
            req_apply_music,
            UiRequest::ApplyMusicWallpaper {
                monitor_key: Some(ref m),
                music: None,
            } if m == r"\\.\DISPLAY2"
        ));
    }

    #[test]
    fn stable_wallpaper_keys_do_not_shift_when_new_items_are_added() {
        let a = stable_wallpaper_key(r"c:\steam\431960\3085606089");
        let b = stable_wallpaper_key(r"c:\steam\431960\3540781237");
        let a_again = stable_wallpaper_key(r"c:\steam\431960\3085606089");
        assert_eq!(a, a_again);
        assert_ne!(a, b);
        assert!(a.starts_with("wp_"));
    }

    #[test]
    fn only_standalone_workshop_copies_are_deletable() {
        let root = std::env::temp_dir().join(format!("frame-ui-copy-{}", std::process::id()));
        let content = root.join("steamapps/workshop/content/431960");
        let item = content.join("123456");
        std::fs::create_dir_all(item.join("materials")).unwrap();
        std::fs::create_dir_all(content.join("notes")).unwrap();
        assert!(is_managed_deletable_path(&item));
        assert!(!is_managed_deletable_path(&content));
        assert!(!is_managed_deletable_path(&content.join("notes")));
        assert!(!is_managed_deletable_path(&item.join("materials")));

        for marker in [
            "libraryfolder.vdf",
            "steamapps/libraryfolders.vdf",
            "steamapps/workshop/appworkshop_431960.acf",
        ] {
            std::fs::write(root.join(marker), "").unwrap();
            assert!(!is_managed_deletable_path(&item), "{marker}");
            std::fs::remove_file(root.join(marker)).unwrap();
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn managed_deletable_path_blocks_system_and_traversal_paths() {
        assert!(!is_managed_deletable_path(Path::new(r"C:\Windows")));
        assert!(!is_managed_deletable_path(
            &crate::sources::external_downloads_dir()
        ));
        assert!(!is_managed_deletable_path(
            &crate::catalog::catalog_install_root()
        ));
        assert!(!is_managed_deletable_path(Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\workshop\content\431960"
        )));
    }
}
