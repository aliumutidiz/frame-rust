//! Typed JSON IPC protocol and ViewModel serializers bridging the Rust backend
//! (`frame-scene`, `frame-desktop-host`, `WallpaperSupervisor`) and the WebView2 UI.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use frame_desktop_host::MonitorInfo;
use frame_scene::{
    AppRule, AppSettings, ComboOption, LibraryScanResult, MonitorPlaylistConfig,
    MusicWallpaperConfig, NamedPlaylist, ProjectProperty, WallpaperLibraryEntry, WallpaperType,
    is_inside_relative, normalize_wallpaper_key,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::CatalogItem;
use crate::protocol::UI_ORIGIN;
use crate::sources::{ExternalSourceQuery, ExternalWallpaperItem};
use crate::supervisor::SupervisorStatus;
use crate::updater::UpdateCheckResult;
use crate::window::WindowsAccentPalette;
use crate::workshop::WorkshopQuery;
use crate::workshop::detect_workshop_dir;

/// What to change of a widget on the desktop; what is absent stays.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct WidgetChange {
    /// Settings to set, by key.
    pub settings: Option<std::collections::BTreeMap<String, serde_json::Value>>,
    /// Back to the widget's own defaults.
    pub reset_settings: bool,
    pub scale: Option<f32>,
    pub locked: Option<bool>,
    pub topmost: Option<bool>,
    pub enabled: Option<bool>,
    pub opacity: Option<f32>,
    pub click_through: Option<bool>,
    /// `stay`, `fade` or `hide`, while the pointer is over it.
    pub hover: Option<String>,
}

/// Incoming JSON message sent from `app.js` via `window.ipc.postMessage(...)`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
pub enum UiRequest {
    /// Initial hydration request once the DOM has mounted.
    Bootstrap,
    /// The Widgets tab asks for the gallery and what is on the desktop.
    WidgetsState,
    /// Put widgets of the library on a screen.
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetsAdd {
        widgets: Vec<String>,
        monitor: Option<String>,
    },
    /// Change all of them at once.
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetsChange {
        #[serde(flatten)]
        change: WidgetChange,
    },
    /// Another design in a widget's place.
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetSwap {
        id: String,
        widget: String,
    },
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetDuplicate {
        id: String,
    },
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetMove {
        id: String,
        monitor: String,
        x: f32,
        y: f32,
    },
    /// Keep the desktop as it is under a name, go back to one, or forget it.
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetLayoutSave {
        name: String,
    },
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetLayoutLoad {
        name: String,
    },
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetLayoutRemove {
        name: String,
    },
    /// Change a widget on the desktop.
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetChange {
        id: String,
        #[serde(flatten)]
        change: WidgetChange,
    },
    #[cfg_attr(not(windows), allow(dead_code))]
    WidgetRemove {
        id: String,
    },
    /// Undo a removal: the widget and its place as they were sent to the window.
    #[cfg(windows)]
    WidgetRestore {
        instance: Box<frame_widgets::config::Instance>,
        place: Option<frame_widgets::config::Place>,
    },
    /// Line the widgets up again.
    WidgetsArrange,
    WidgetsOpenFolder,
    /// Persist and apply the selected UI language immediately.
    SetLanguage {
        /// Language code (`"en"`, `"zh-CN"`, `"tr"`, `"es"`, `"ar"`, `"fa"`, `"fr"`, `"vi"`, or `"ru"`).
        language: String,
    },
    /// Re-scan Steam Workshop, WE default presets, and custom directories.
    RefreshLibrary,
    /// Open the system's display settings, where monitors are arranged.
    OpenDisplaySettings,
    /// The setup notice's **Enable** button (GNOME Shell extension).
    #[cfg(target_os = "linux")]
    EnableGnomeExtension,
    /// Settings' **Quit** button; a panel without tray icons offers no other way to quit.
    #[cfg(target_os = "linux")]
    QuitApp,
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
    /// Choose a music file to play with a wallpaper, in place of its own sound.
    PickWallpaperMusic {
        /// Wallpaper directory or file path.
        path: String,
    },
    /// Remove the music added to a wallpaper.
    ClearWallpaperMusic {
        /// Wallpaper directory or file path.
        path: String,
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
        /// Mirror wallpaper horizontally (#93).
        #[serde(default)]
        flip_x: Option<bool>,
        /// Mirror wallpaper vertically (#93).
        #[serde(default)]
        flip_y: Option<bool>,
        /// Which part `cover` keeps in view, `0.0..=1.0` across and down.
        #[serde(default)]
        position_x: Option<f32>,
        #[serde(default)]
        position_y: Option<f32>,
        /// How much closer the picture is shown, `1.0..=3.0`.
        #[serde(default)]
        zoom: Option<f32>,
        /// When a video stops: `-1` never, `0` after playing once, else after that many seconds.
        #[serde(default)]
        stop_after: Option<i32>,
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
        /// Minutes between wallpapers, when changed (`0` = off).
        #[serde(default)]
        interval_minutes: Option<u32>,
        /// Rotate through favorites only while no playlist is active, when changed.
        #[serde(default)]
        favorites_only: Option<bool>,
        /// Rotate in random order, when changed.
        #[serde(default)]
        shuffle: Option<bool>,
        #[serde(default)]
        change_on_start: Option<bool>,
    },
    /// Show the first wallpaper of a playlist or folder now, and go on through it.
    #[serde(rename_all = "camelCase")]
    PlayPlaylist {
        /// `None` for the whole library, or the favorites.
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        favorites: bool,
        /// Device name of one display, `None` for all of them.
        #[serde(default)]
        monitor: Option<String>,
        /// Minutes between wallpapers (`0` = only by hand).
        interval_minutes: u32,
    },
    /// The Widgets tab was pointed out or opened: never point it out again.
    WidgetsTabSeen,
    /// Change which playlist plays from when in the day.
    SaveDayPlaylists {
        enabled: bool,
        times: Vec<frame_scene::PlaylistTime>,
    },
    /// Change how long one wallpaper may stay on an OLED display.
    #[serde(rename_all = "camelCase")]
    SaveOledCare {
        enabled: bool,
        max_minutes: u32,
        /// Device names of the displays that are not OLED.
        excluded_displays: BTreeSet<String>,
    },
    /// Persist the user's own keyboard shortcuts.
    SaveShortcuts {
        /// All of them.
        shortcuts: Vec<frame_scene::Shortcut>,
    },
    /// Persist the folders the library is sorted into.
    SaveFolders {
        /// All user-defined folders.
        folders: Vec<NamedPlaylist>,
        /// Whether "All" leaves out the wallpapers that are in a folder.
        #[serde(default)]
        hide_in_all: Option<bool>,
    },
    /// Advance to the next wallpaper in the active playlist or library immediately.
    NextWallpaper,
    /// Advance only a single display to the next wallpaper from its assigned playlist (#78).
    NextWallpaperForMonitor {
        /// Display device name (e.g. `\\.\DISPLAY1`) or `"default"`.
        #[serde(rename = "monitorKey", alias = "monitor_key")]
        monitor_key: String,
    },
    /// Assign or clear a per-display playlist and/or rotation interval override (#78).
    SetMonitorPlaylist {
        /// Display device name (e.g. `\\.\DISPLAY1`).
        #[serde(rename = "monitorKey", alias = "monitor_key")]
        monitor_key: String,
        /// Named playlist ID, `"__all__"`, `"__off__"`, or `None` to inherit global.
        #[serde(default, rename = "playlistId", alias = "playlist_id")]
        playlist_id: Option<String>,
        /// Optional auto-cycle interval in minutes (`None` = inherit global, `Some(0)` = off).
        #[serde(default, rename = "intervalMinutes", alias = "interval_minutes")]
        interval_minutes: Option<u32>,
    },
    /// Safely delete a downloaded external or catalog wallpaper from `%LOCALAPPDATA%\frame-rust\{downloads,catalog}\`.
    DeleteDownloadedWallpaper {
        /// Managed wallpaper directory path on disk.
        path: String,
    },
    /// Hide a scanned/Workshop wallpaper from the Installed library without deleting files on disk (#77).
    HideWallpaper {
        /// Wallpaper directory or file path.
        path: String,
    },
    /// Restore all user-hidden library wallpapers (#77).
    RestoreHiddenWallpapers,
    /// Add the folders and screen playlists of Wallpaper Engine to the library (#224).
    ImportWallpaperEngine,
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
        /// Pause while Windows 11's Energy Saver is on.
        #[serde(default)]
        pause_on_energy_saver: Option<bool>,
        /// Unload scene GPU textures and swapchains while paused to free VRAM (#27).
        #[serde(default)]
        pause_free_memory: Option<bool>,
        /// Show the last picture of the wallpaper while it loads again.
        #[serde(default)]
        wallpaper_cache: Option<bool>,
        /// Fade from one wallpaper to the next.
        #[serde(default)]
        smooth_transition: Option<bool>,
        /// Automatically mute wallpaper audio when another application plays audio.
        #[serde(default)]
        mute_on_other_audio: Option<bool>,
        /// Mute wallpaper audio while a fullscreen application is open on any monitor.
        #[serde(default)]
        mute_on_fullscreen: Option<bool>,
        /// Mute wallpaper audio while a maximized window is open on any monitor.
        #[serde(default)]
        mute_on_maximized: Option<bool>,
        /// Pause while any application has the focus.
        #[serde(default)]
        pause_on_focus: Option<bool>,
        /// Pause every display with the one a window covers.
        #[serde(default)]
        pause_all_displays: Option<bool>,
        /// Play again after this many minutes without sound from any application (`0` = never).
        #[serde(default)]
        resume_audio_minutes: Option<u32>,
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
        /// Clone mode: decode a video once for all displays.
        #[serde(default)]
        single_decode_clone: Option<bool>,
        /// Close window to system tray instead of exiting (`default: true`).
        close_to_tray: Option<bool>,
        /// Hide the desktop icons after this many idle minutes (`0` = never).
        #[serde(default)]
        hide_desktop_icons_minutes: Option<u32>,
        #[serde(default)]
        hide_taskbar_when_idle: Option<bool>,
        #[serde(default)]
        parallax_off: Option<bool>,
        #[serde(default)]
        sound_reaction_off: Option<bool>,
        /// Start `frame-ui --minimized` automatically when signing into Windows.
        start_with_windows: Option<bool>,
        /// Let web wallpapers redirect to `https://` websites (Linux only; absent elsewhere).
        #[serde(default)]
        allow_web_redirects: Option<bool>,
        #[serde(default)]
        allow_web_pointer_input: Option<bool>,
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
        /// UI language code (`"en"`, `"zh-CN"`, `"tr"`, `"es"`, `"ar"`, `"fa"`, `"fr"`, `"vi"`, or `"ru"`).
        #[serde(default)]
        language: Option<String>,
        /// Optional manual WE `assets/` path override.
        we_assets_override: Option<String>,
        /// Proxy YouTube is reached through, empty for none.
        #[serde(default)]
        youtube_proxy: Option<String>,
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
    /// **Try on desktop** on a wallpaper in the library: play it without saving it.
    TryWallpaper {
        /// Library path to launch.
        path: String,
        /// Display title.
        title: Option<String>,
        /// Target monitor key, as in [`Self::ApplyWallpaper`].
        monitor_key: Option<String>,
    },
    /// **Try on desktop** on a Discover item: download it to the trial folder and play it.
    TryExternalWallpaper {
        /// Selected item metadata.
        item: ExternalWallpaperItem,
    },
    /// **Try on desktop** on a Free Catalog item.
    TryCatalogItem {
        /// Catalog ID.
        id: String,
    },
    /// The trial bar's **Keep**: save the tried wallpaper as Apply does.
    TryKeep {
        /// [`UiTrial::id`], so a late click cannot act on a newer trial.
        id: u64,
    },
    /// The trial bar's **Go back** or, while downloading, **Cancel**.
    TryGoBack {
        /// [`UiTrial::id`].
        id: u64,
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
    /// Choose a local Music backdrop in the native file picker.
    PickMusicBackground {
        /// Include edits still pending in the UI.
        music: UiMusicSettingsDto,
    },
    /// Stop Music without stopping unrelated wallpaper workers.
    StopMusicWallpaper,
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
    /// A command of the Browse Folder picker.
    Picker {
        /// What the picker asks for.
        action: crate::browse::PickerAction,
    },
    /// A folder or several files dropped onto the window; the page cannot send this.
    #[serde(skip_deserializing)]
    PickerDrop {
        /// Dropped paths.
        paths: Vec<String>,
    },
}

fn default_true_ipc() -> bool {
    true
}

/// The wallpaper being tried, pushed to `window.__frameReceiveTrial(...)`; `null` for none.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiTrial {
    /// Identifies this trial in [`UiRequest::TryKeep`] and [`UiRequest::TryGoBack`].
    pub id: u64,
    /// Wallpaper title.
    pub title: String,
    /// The Discover item's ID while it downloads; `None` once it plays.
    pub downloading: Option<String>,
    /// Seconds until the old wallpaper comes back by itself.
    pub seconds_left: u64,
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
    /// Whether this binary is running from a portable ZIP extraction rather than an MSI install.
    pub is_portable_install: bool,
    /// Point out the Widgets tab, which is new to this user.
    pub widgets_hint: bool,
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
    /// `"ok"`, `"info"`, or `"error"`; on Linux also `"setup"`, an error about the GNOME extension.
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
    /// Virtual desktop left X coordinate (logical on Linux).
    pub x: i32,
    /// Virtual desktop top Y coordinate (logical on Linux).
    pub y: i32,
    /// Width in the same coordinates as `x`, for drawing the display map.
    pub map_width: u32,
    /// Height in the same coordinates as `y`.
    pub map_height: u32,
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
    /// Picture or other media file inside an installed project, for the Music background list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music_background_file: Option<String>,
    /// Normalized lowercase path key for matching assignments.
    pub norm_key: String,
    /// When the wallpaper appeared here and when it last changed, in seconds since 1970; 0 if the
    /// file system does not say.
    pub added_at: u64,
    pub updated_at: u64,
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
    /// File name of the music added to this wallpaper.
    pub music_name: Option<String>,
    /// Whether music can be added: not for streams, applications or Live2D models.
    pub can_add_music: bool,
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
    /// Per-wallpaper horizontal mirror toggle (#93).
    pub flip_x: bool,
    /// Per-wallpaper vertical mirror toggle (#93).
    pub flip_y: bool,
    /// Which part `cover` keeps in view, `0.0..=1.0` across.
    pub position_x: f32,
    /// The same from top to bottom.
    pub position_y: f32,
    /// How much closer the picture is shown, `1.0..=3.0`.
    pub zoom: f32,
    /// When a video stops: `-1` never, `0` after playing once, else after that many seconds.
    pub stop_after: i32,
}

/// The saved limit as the page knows it, where `-1` stands for looping.
pub(crate) fn stop_after_to_ui(limit: Option<u32>) -> i32 {
    limit.map_or(-1, |seconds| i32::try_from(seconds).unwrap_or(i32::MAX))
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
    /// Enable the visualizer. Audio-reactive scenes can also request loopback capture.
    pub visualizer_enabled: bool,
    /// Visualizer style: `"bars"`, `"mirror"`, or `"wave"`.
    pub visualizer_style: String,
    /// Backdrop style: `"blur"`, `"gradient"`, or `"minimal"`.
    pub backdrop_style: String,
    /// Local picture shown behind the Music overlay.
    pub background_path: Option<String>,
    /// Project directory of the Wallpaper Engine scene rendered behind Music.
    pub background_wallpaper_path: Option<String>,
    /// Sampling radius in pixels.
    pub background_blur: u8,
    /// Background brightness percentage.
    pub background_brightness: u8,
    /// Opacity over the built-in background, in percent.
    pub background_opacity: u8,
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
            background_path: m.background_path.clone(),
            background_wallpaper_path: m.background_wallpaper_path.clone(),
            background_blur: m.background_blur,
            background_brightness: m.background_brightness,
            background_opacity: m.background_opacity,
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
            background_path: self.background_path.clone(),
            background_wallpaper_path: self.background_wallpaper_path.clone(),
            background_blur: self.background_blur,
            background_brightness: self.background_brightness,
            background_opacity: self.background_opacity,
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
    /// Host operating system (`"windows"` or `"linux"`), used by the UI for platform wording.
    pub platform: &'static str,
    #[cfg(target_os = "linux")]
    pub plasma: bool,
    /// UI language code (`"en"`, `"zh-CN"`, `"tr"`, `"es"`, `"ar"`, `"fa"`, `"fr"`, `"vi"`, or `"ru"`).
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
    /// Pause while Windows 11's Energy Saver is on.
    pub pause_on_energy_saver: bool,
    /// Unload scene GPU memory while paused ("Stop (free memory)").
    pub pause_free_memory: bool,
    /// Show the last picture of the wallpaper while it loads again.
    pub wallpaper_cache: bool,
    /// Fade from one wallpaper to the next.
    pub smooth_transition: bool,
    /// Automatically mute wallpaper audio when another app is playing sound.
    pub mute_on_other_audio: bool,
    /// Mute wallpaper audio while a fullscreen application is open on any monitor.
    pub mute_on_fullscreen: bool,
    /// Mute wallpaper audio while a maximized window is open on any monitor.
    pub mute_on_maximized: bool,
    /// Pause while any application has the focus.
    pub pause_on_focus: bool,
    /// Pause every display with the one a window covers.
    pub pause_all_displays: bool,
    pub resume_audio_minutes: u32,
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
    /// Folders the library is sorted into.
    pub library_folders: Vec<NamedPlaylist>,
    /// The user's own keyboard shortcuts.
    pub shortcuts: Vec<frame_scene::Shortcut>,
    /// Whether "All" leaves out the wallpapers that are in a folder.
    pub hide_foldered_in_all: bool,
    /// Active named playlist ID (if selected).
    pub active_playlist_id: Option<String>,
    /// Optional per-display playlist and interval overrides (#78).
    pub monitor_playlists: BTreeMap<String, MonitorPlaylistConfig>,
    /// Longest time one wallpaper stays on an OLED display.
    pub oled_care: frame_scene::OledCare,
    pub day_playlists: frame_scene::DayPlaylists,
    /// Number of wallpapers currently hidden from the Installed library (#77).
    pub hidden_count: usize,
    /// Prefer discrete/high-performance GPU.
    pub high_perf_gpu: bool,
    /// Decode a cloned video once for all displays.
    pub single_decode_clone: bool,
    /// Web wallpapers may redirect to `https://` websites (read by the Linux web host only).
    pub allow_web_redirects: bool,
    pub allow_web_pointer_input: bool,
    /// Minimize UI window to system tray on close (`X`).
    pub close_to_tray: bool,
    pub hide_desktop_icons_minutes: u32,
    pub hide_taskbar_when_idle: bool,
    pub parallax_off: bool,
    pub sound_reaction_off: bool,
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
    /// Change the wallpaper when the app starts.
    pub playlist_change_on_start: bool,
    /// Optional WE `assets/` path override.
    pub we_assets_override: Option<String>,
    /// Proxy YouTube is reached through, empty for none.
    pub youtube_proxy: String,
    /// Custom library folder paths.
    pub extra_library_dirs: Vec<String>,
    /// Built-in Now Playing / Music wallpaper toggles.
    pub music: UiMusicSettingsDto,
}

impl From<&AppSettings> for UiSettingsDto {
    fn from(s: &AppSettings) -> Self {
        Self {
            platform: std::env::consts::OS,
            #[cfg(target_os = "linux")]
            plasma: frame_desktop_host::DesktopHost::is_plasma_session(),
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
            pause_on_energy_saver: s.pause_on_energy_saver,
            pause_free_memory: s.pause_free_memory,
            wallpaper_cache: s.wallpaper_cache,
            smooth_transition: s.smooth_transition,
            mute_on_other_audio: s.mute_on_other_audio,
            mute_on_fullscreen: s.mute_on_fullscreen,
            mute_on_maximized: s.mute_on_maximized,
            pause_on_focus: s.pause_on_focus,
            pause_all_displays: s.pause_all_displays,
            resume_audio_minutes: s.resume_audio_minutes,
            display_mode: s.display_mode.clone(),
            default_monitor: s.resolved_default_monitor().to_string(),
            global_hotkeys_enabled: s.global_hotkeys_enabled,
            app_rules: s.app_rules.clone(),
            playlists: s.playlists.clone(),
            library_folders: s.library_folders.clone(),
            shortcuts: s.shortcuts.clone(),
            hide_foldered_in_all: s.hide_foldered_in_all,
            active_playlist_id: s.active_playlist_id.clone(),
            monitor_playlists: s.monitor_playlists.clone(),
            oled_care: s.oled_care.clone(),
            day_playlists: s.day_playlists.clone(),
            hidden_count: s.hidden_wallpapers.len(),
            high_perf_gpu: s.high_perf_gpu,
            single_decode_clone: s.single_decode_clone,
            allow_web_redirects: s.allow_web_redirects,
            allow_web_pointer_input: s.allow_web_pointer_input,
            close_to_tray: s.close_to_tray,
            hide_desktop_icons_minutes: s.hide_desktop_icons_minutes,
            hide_taskbar_when_idle: s.hide_taskbar_when_idle,
            parallax_off: s.parallax_off,
            sound_reaction_off: s.sound_reaction_off,
            start_with_windows: s.start_with_windows,
            sync_windows_wallpaper: s.sync_windows_wallpaper,
            sync_windows_lockscreen: s.sync_windows_lockscreen,
            check_for_updates: s.check_for_updates,
            onboarding_completed: s.onboarding_completed,
            workshop_notice_dismissed: s.workshop_notice_dismissed,
            playlist_interval_minutes: s.playlist_interval_minutes,
            playlist_favorites_only: s.playlist_favorites_only,
            playlist_shuffle: s.playlist_shuffle,
            playlist_change_on_start: s.playlist_change_on_start,
            youtube_proxy: s.youtube_proxy.clone(),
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

    // Each item asks the file system a few things; a large library does that on a few threads.
    let built = frame_scene::parallel_map(&scan.entries, |entry| {
        if settings.is_hidden(&entry.dir) {
            return None;
        }
        let norm_key = normalize_wallpaper_key(&entry.dir);
        let key = stable_wallpaper_key(&norm_key);
        let fallback_video = (entry.preview_path.is_none()
            && entry.wallpaper_type == WallpaperType::Video
            // A single media file is its own folder; any other entry comes from `project.json`.
            && (entry.entry_file == entry.dir
                || is_inside_relative(entry.project.file.trim()))
            && entry.entry_file.is_file()
            && crate::protocol::is_video_preview_path(&entry.entry_file))
        .then_some(entry.entry_file.as_path());
        let preview = entry.preview_path.as_deref().or(fallback_video);
        let (preview_url, preview_thumb_url, preview_is_animated) = if let Some(p) = preview {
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
        Some((item, preview.map(Path::to_path_buf)))
    });
    for (item, preview) in built.into_iter().flatten() {
        if let Some(preview) = preview {
            previews.insert(item.key.clone(), preview);
        }
        seen_norm.insert(item.norm_key.clone());
        items.push(item);
    }

    for imp in &settings.imported_wallpapers {
        if !imp.exists() || settings.is_hidden(imp) {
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
            format!("{UI_ORIGIN}/preview/{key}?v={v}"),
            format!("{UI_ORIGIN}/preview/{key}?mode=thumb&v={v}"),
            is_animated,
        ),
        None => (
            format!("{UI_ORIGIN}/preview/{key}"),
            format!("{UI_ORIGIN}/preview/{key}?mode=thumb"),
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
            .map(str::trim)
            .filter(|rel| is_inside_relative(rel))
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
                    .filter(|p| is_inside_relative(p.file.trim()))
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
            can_add_music: can_add_music(&wallpaper_type, path),
            wallpaper_type,
            source: "Imported".to_string(),
            path: path.to_string_lossy().into_owned(),
            music_background_file: project
                .as_ref()
                .filter(|p| is_inside_relative(p.file.trim()))
                .and_then(|p| p.resolve_entry_path(path).ok())
                .map(|p| p.to_string_lossy().into_owned()),
            norm_key: norm_key.to_string(),
            added_at: file_times(path).0,
            updated_at: file_times(path).1,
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
            is_deletable: is_managed_deletable_path(path, settings),
            tags: project.as_ref().map(|p| p.tags.clone()).unwrap_or_default(),
            content_rating: project.as_ref().and_then(|p| p.contentrating.clone()),
            description: None,
            properties,
            overrides: settings.property_overrides_for_path(path),
            audio_muted: settings.audio_override_for_path(path).muted,
            audio_volume: settings.audio_override_for_path(path).volume,
            music_name: music_name(settings, path),
            alignment: disp.alignment,
            playback_speed: disp.playback_speed,
            saturation: disp.saturation,
            hue: disp.hue,
            brightness: disp.brightness,
            contrast: disp.contrast,
            gamma: disp.gamma,
            flip_x: disp.flip_x,
            flip_y: disp.flip_y,
            position_x: disp.position_x,
            position_y: disp.position_y,
            zoom: disp.zoom,
            stop_after: stop_after_to_ui(disp.stop_after),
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
        music_background_file: None,
        norm_key: norm_key.to_string(),
        added_at: file_times(path).0,
        updated_at: file_times(path).1,
        preview_url,
        preview_thumb_url,
        preview_is_animated,
        audio_reactive: false,
        media_integration: false,
        is_favorite: settings.is_favorite(path),
        is_imported: true,
        is_deletable: is_managed_deletable_path(path, settings),
        tags: Vec::new(),
        content_rating: Some("Everyone".to_string()),
        description: None,
        properties: Vec::new(),
        overrides: BTreeMap::new(),
        audio_muted: settings.audio_override_for_path(path).muted,
        audio_volume: settings.audio_override_for_path(path).volume,
        music_name: music_name(settings, path),
        can_add_music: can_add_music(wallpaper_type, path),
        alignment: disp.alignment,
        playback_speed: disp.playback_speed,
        saturation: disp.saturation,
        hue: disp.hue,
        brightness: disp.brightness,
        contrast: disp.contrast,
        gamma: disp.gamma,
        flip_x: disp.flip_x,
        flip_y: disp.flip_y,
        position_x: disp.position_x,
        position_y: disp.position_y,
        zoom: disp.zoom,
        stop_after: stop_after_to_ui(disp.stop_after),
    })
}

/// When the wallpaper at `path` appeared and when it last changed, in seconds since 1970. For a
/// Workshop item those are when Steam downloaded it and when it last updated it.
fn file_times(path: &Path) -> (u64, u64) {
    let seconds = |time: std::io::Result<std::time::SystemTime>| {
        time.ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_secs())
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    let project = std::fs::metadata(path.join("project.json")).ok();
    let changed = seconds(project.as_ref().unwrap_or(&meta).modified());
    // Not every file system records a creation time.
    let added = seconds(meta.created());
    (if added == 0 { changed } else { added }, changed)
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

    let (added_at, updated_at) = file_times(&entry.dir);

    UiWallpaperItem {
        key: key.to_string(),
        id: entry.id.clone(),
        title: entry.title.clone(),
        wallpaper_type: entry.type_label().to_string(),
        source: entry.source.label().to_string(),
        path: entry.dir.to_string_lossy().into_owned(),
        music_background_file: is_inside_relative(entry.project.file.trim())
            .then(|| entry.entry_file.to_string_lossy().into_owned()),
        norm_key: normalize_wallpaper_key(&entry.dir),
        added_at,
        updated_at,
        preview_url,
        preview_thumb_url,
        preview_is_animated,
        audio_reactive: entry.project.general.supportsaudioprocessing,
        media_integration: entry.project.general.supportsmultimedia,
        is_favorite: settings.is_favorite(&entry.dir),
        is_imported: false,
        is_deletable: is_managed_deletable_path(&entry.dir, settings),
        tags: entry.project.tags.clone(),
        content_rating: entry.project.contentrating.clone(),
        description,
        properties,
        overrides,
        audio_muted: audio_ov.muted,
        audio_volume: audio_ov.volume,
        music_name: file_name_of(audio_ov.music_path.as_deref()),
        can_add_music: can_add_music(entry.type_label(), &entry.dir),
        alignment: disp.alignment,
        playback_speed: disp.playback_speed,
        saturation: disp.saturation,
        hue: disp.hue,
        brightness: disp.brightness,
        contrast: disp.contrast,
        gamma: disp.gamma,
        flip_x: disp.flip_x,
        flip_y: disp.flip_y,
        position_x: disp.position_x,
        position_y: disp.position_y,
        zoom: disp.zoom,
        stop_after: stop_after_to_ui(disp.stop_after),
    }
}

/// Returns `true` strictly when `path` is a child inside `frame-rust`'s own managed
/// `%LOCALAPPDATA%\frame-rust\downloads\` or `%LOCALAPPDATA%\frame-rust\catalog\` directories,
/// or a Workshop item in a copy kept outside Steam (see [`is_standalone_workshop_copy`]). A copy
/// item must also be a real folder of the Workshop collection the app itself uses, and nothing in
/// a folder or file the user added to the library.
#[must_use]
pub fn is_managed_deletable_path(path: &Path, settings: &AppSettings) -> bool {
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
        // A link would only lose the link itself, and links are the user's own.
        && std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
        && !touches_user_path(path, &canon_target, settings)
        && canon_target
            .parent()
            .is_some_and(|content| is_app_workshop_dir(content, settings))
}

/// `true` if `path` is, holds or lies inside a folder or file the user added to the library.
/// Letter case is ignored, which can only refuse more.
fn touches_user_path(path: &Path, canon_target: &Path, settings: &AppSettings) -> bool {
    let fold = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let overlaps = |a: &Path, b: &Path| {
        let (a, b) = (fold(a), fold(b));
        a.starts_with(&b) || b.starts_with(&a)
    };
    settings
        .extra_library_dirs
        .iter()
        .chain(&settings.imported_wallpapers)
        .any(|added| {
            // As written too: an added folder may reach the item through a link.
            path.starts_with(added)
                || std::fs::canonicalize(added).is_ok_and(|added| overlaps(canon_target, &added))
        })
}

/// `true` if `content` is the Workshop collection of the Wallpaper Engine copy the assets setting
/// points to, or the one [`detect_workshop_dir`] finds.
fn is_app_workshop_dir(content: &Path, settings: &AppSettings) -> bool {
    let is_content = |dir: PathBuf| std::fs::canonicalize(dir).is_ok_and(|d| d == content);
    let assets = settings.we_assets_override.as_deref();
    assets
        // `<root>/steamapps/common/wallpaper_engine/assets`
        .and_then(|a| a.ancestors().nth(3))
        .is_some_and(|steamapps| is_content(steamapps.join("workshop/content/431960")))
        || detect_workshop_dir(assets).is_some_and(is_content)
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
    // A marker that cannot be checked counts as present.
    if !steam_markers
        .iter()
        .all(|marker| matches!(marker.try_exists(), Ok(false)))
    {
        return false;
    }
    // Every installed game leaves an `appmanifest_<id>.acf` in its Steam library.
    std::fs::read_dir(steamapps).is_ok_and(|entries| {
        !entries.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with("appmanifest_") && name.ends_with(".acf")
        })
    })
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
        readable_label(stripped)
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

/// Left, top, width and height of a monitor in the one coordinate space that all monitors
/// share: virtual screen pixels on Windows.
#[cfg(not(target_os = "linux"))]
fn desktop_rect(m: &MonitorInfo) -> (i32, i32, u32, u32) {
    (
        m.bounds.left,
        m.bounds.top,
        m.bounds.width(),
        m.bounds.height(),
    )
}

/// Left, top, width and height of a monitor in the desktop's logical coordinates, as GNOME
/// reports them. On Linux [`MonitorInfo::bounds`] is the logical rectangle times the monitor's
/// own scale, so bounds of differently scaled monitors do not share a coordinate space.
#[cfg(target_os = "linux")]
fn desktop_rect(m: &MonitorInfo) -> (i32, i32, u32, u32) {
    let to_logical = 96.0 / f64::from(m.dpi_x.max(48));
    let scaled = |v: f64| (v * to_logical).round();
    (
        scaled(f64::from(m.bounds.left)) as i32,
        scaled(f64::from(m.bounds.top)) as i32,
        scaled(f64::from(m.bounds.width())) as u32,
        scaled(f64::from(m.bounds.height())) as u32,
    )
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
            let (x, y, map_width, map_height) = desktop_rect(m);
            UiMonitorItem {
                device_name: m.device_name.clone(),
                label: crate::i18n::tr_fmt(
                    &settings.language,
                    "monitor.displayName",
                    "Display {number}",
                    &[("number", number.as_str())],
                ),
                is_primary: m.is_primary,
                x,
                y,
                map_width,
                map_height,
                width: m.bounds.width(),
                height: m.bounds.height(),
                dpi_percent,
                assigned_path,
            }
        })
        .collect()
}

/// Wallpaper Engine stores its built-in property names as localization keys such as
/// `ui_browse_properties_scheme_color`; shows those as words (`Scheme color`).
fn readable_label(label: String) -> String {
    let Some(words) = label.strip_prefix("ui_browse_properties_") else {
        return label;
    };
    let mut words = words.replace('_', " ");
    if let Some(first) = words.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    words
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

fn can_add_music(wallpaper_type: &str, path: &std::path::Path) -> bool {
    matches!(wallpaper_type, "Scene" | "Video" | "Web" | "Image" | "GIF")
        && !frame_scene::is_stream_wallpaper_dir(path)
}

fn file_name_of(path: Option<&std::path::Path>) -> Option<String> {
    path?.file_name().map(|n| n.to_string_lossy().into_owned())
}

fn music_name(settings: &AppSettings, wallpaper: &std::path::Path) -> Option<String> {
    file_name_of(
        settings
            .audio_override_for_path(wallpaper)
            .music_path
            .as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_background_round_trips_through_the_ui() {
        let dto: UiMusicSettingsDto = serde_json::from_value(serde_json::json!({
            "backgroundWallpaperPath": "My wallpapers/Waves",
            "backgroundPath": "old.png"
        }))
        .unwrap();
        let saved = dto.to_config();
        let snapshot = serde_json::to_value(UiMusicSettingsDto::from(&saved)).unwrap();
        assert_eq!(snapshot["backgroundWallpaperPath"], "My wallpapers/Waves");
        assert!(snapshot["backgroundPath"].is_null());

        let picture: UiMusicSettingsDto =
            serde_json::from_str(r#"{"backgroundPath":"cover.png"}"#).unwrap();
        assert_eq!(picture.to_config().background_wallpaper_path, None);
        assert_eq!(
            picture.to_config().background_path.as_deref(),
            Some("cover.png")
        );
    }

    #[test]
    fn preview_and_entry_paths_cannot_leave_the_wallpaper_folder() {
        let root =
            std::env::temp_dir().join(format!("frame_rust_ui_escape_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("wallpaper");
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["outside.jpg", "outside.mp4"] {
            std::fs::write(root.join(name), b"x").unwrap();
        }
        let absolute = |name: &str| root.join(name).to_string_lossy().into_owned();
        for (preview, file) in [
            ("../outside.jpg".to_string(), "../outside.mp4".to_string()),
            (absolute("outside.jpg"), absolute("outside.mp4")),
        ] {
            let project = serde_json::json!({"type": "video", "preview": preview, "file": file});
            std::fs::write(dir.join("project.json"), project.to_string()).unwrap();

            let mut previews = HashMap::new();
            let item =
                imported_path_to_ui("wp", &dir, "wp", &mut previews, &AppSettings::default())
                    .unwrap();
            assert_eq!(item.preview_url, None, "{preview}");
            assert!(previews.is_empty(), "{previews:?}");

            let scan = LibraryScanResult {
                entries: vec![
                    WallpaperLibraryEntry::from_dir(
                        &dir,
                        frame_scene::WallpaperSource::CustomFolder,
                    )
                    .unwrap(),
                ],
                ..LibraryScanResult::default()
            };
            let (items, previews) = build_library_items(&scan, &AppSettings::default());
            assert_eq!(items[0].preview_url, None, "{file}");
            assert!(previews.is_empty(), "{previews:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shows_built_in_property_keys_as_words() {
        let label = |text: &str| readable_label(text.to_string());
        assert_eq!(label("ui_browse_properties_scheme_color"), "Scheme color");
        assert_eq!(label("Wave Speed"), "Wave Speed");
        assert_eq!(label("ui_browse_properties_"), "");
    }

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

        let arrange: UiRequest = serde_json::from_str(r#"{"cmd":"openDisplaySettings"}"#).unwrap();
        assert!(matches!(arrange, UiRequest::OpenDisplaySettings));

        let lang: UiRequest =
            serde_json::from_str(r#"{"cmd":"setLanguage","language":"zh-CN"}"#).unwrap();
        assert!(matches!(lang, UiRequest::SetLanguage { language } if language == "zh-CN"));

        let lang_tr: UiRequest =
            serde_json::from_str(r#"{"cmd":"setLanguage","language":"tr"}"#).unwrap();
        assert!(matches!(lang_tr, UiRequest::SetLanguage { language } if language == "tr"));

        let lang_fa: UiRequest =
            serde_json::from_str(r#"{"cmd":"setLanguage","language":"fa"}"#).unwrap();
        assert!(matches!(lang_fa, UiRequest::SetLanguage { language } if language == "fa"));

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

        let custom: UiRequest = serde_json::from_str(
            r#"{"cmd":"pickMusicBackground","music":{"backgroundPath":"sky.png","backgroundOpacity":64}}"#,
        )
        .unwrap();
        assert!(matches!(
            custom,
            UiRequest::PickMusicBackground { music }
                if music.background_path.as_deref() == Some("sky.png")
                    && music.to_config().background_opacity == 64
                    && music.background_brightness == 75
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

    /// A Wallpaper Engine copy under a fresh temporary folder, with the settings pointing at it.
    fn workshop_copy(name: &str) -> (PathBuf, PathBuf, AppSettings) {
        let root = std::env::temp_dir().join(format!("frame-ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let content = root.join("steamapps/workshop/content/431960");
        std::fs::create_dir_all(content.join("123456/materials")).unwrap();
        let settings = AppSettings {
            we_assets_override: Some(root.join("steamapps/common/wallpaper_engine/assets")),
            ..AppSettings::default()
        };
        std::fs::create_dir_all(settings.we_assets_override.as_ref().unwrap()).unwrap();
        (root, content, settings)
    }

    #[test]
    fn only_standalone_workshop_copies_are_deletable() {
        let (root, content, settings) = workshop_copy("copy");
        let item = content.join("123456");
        std::fs::create_dir_all(content.join("notes")).unwrap();
        std::fs::write(content.join("777"), "a file, not an item").unwrap();
        assert!(is_managed_deletable_path(&item, &settings));
        assert!(!is_managed_deletable_path(&root, &settings));
        assert!(!is_managed_deletable_path(&content, &settings));
        assert!(!is_managed_deletable_path(
            &content.join("notes"),
            &settings
        ));
        assert!(!is_managed_deletable_path(&content.join("777"), &settings));
        assert!(!is_managed_deletable_path(
            &item.join("materials"),
            &settings
        ));
        assert!(!is_managed_deletable_path(&item.join(".."), &settings));

        for marker in [
            "libraryfolder.vdf",
            "steamapps/libraryfolders.vdf",
            "steamapps/workshop/appworkshop_431960.acf",
            "steamapps/appmanifest_431960.acf",
        ] {
            std::fs::write(root.join(marker), "").unwrap();
            assert!(!is_managed_deletable_path(&item, &settings), "{marker}");
            std::fs::remove_file(root.join(marker)).unwrap();
        }
        // The same layout the app does not use as its own collection stays.
        assert!(!is_managed_deletable_path(&item, &AppSettings::default()));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn folders_the_user_added_are_never_deletable() {
        let (root, content, settings) = workshop_copy("added");
        let item = content.join("123456");
        let upper = PathBuf::from(root.to_string_lossy().to_uppercase());
        for added in [
            root.clone(),
            content.clone(),
            item.clone(),
            item.join("materials"),
            content.join("123456/../123456"),
        ] {
            let mut linked = settings.clone();
            linked.extra_library_dirs = vec![added.clone()];
            assert!(!is_managed_deletable_path(&item, &linked), "{added:?}");
            let mut imported = settings.clone();
            imported.imported_wallpapers = vec![added.clone()];
            assert!(!is_managed_deletable_path(&item, &imported), "{added:?}");
        }
        // A folder that differs only in case may be the same one on Windows.
        if upper.exists() {
            let mut cased = settings.clone();
            cased.extra_library_dirs = vec![upper];
            assert!(!is_managed_deletable_path(&item, &cased));
        }
        let mut elsewhere = settings.clone();
        elsewhere.extra_library_dirs = vec![root.join("steamapps/common")];
        assert!(is_managed_deletable_path(&item, &elsewhere));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn links_are_never_deletable_nor_followed() {
        use std::os::unix::fs::symlink;
        let (root, content, mut settings) = workshop_copy("links");
        let item = content.join("123456");
        let mine = root.join("mine");
        std::fs::create_dir_all(mine.join("photos")).unwrap();
        std::fs::write(mine.join("photos/keep.txt"), "keep").unwrap();

        // An item that is a link to the user's folder, or to another item.
        symlink(mine.join("photos"), content.join("2")).unwrap();
        symlink(&item, content.join("3")).unwrap();
        assert!(!is_managed_deletable_path(&content.join("2"), &settings));
        assert!(!is_managed_deletable_path(&content.join("3"), &settings));
        // A link in a folder the user added, pointing at a copy item.
        symlink(&item, mine.join("favorite")).unwrap();
        symlink(&content, mine.join("all")).unwrap();
        assert!(!is_managed_deletable_path(
            &mine.join("favorite"),
            &settings
        ));
        settings.extra_library_dirs = vec![mine.clone()];
        assert!(!is_managed_deletable_path(
            &mine.join("all/123456"),
            &settings
        ));
        settings.extra_library_dirs.clear();

        // A link inside a deleted item goes away without what it points to.
        symlink(mine.join("photos"), item.join("materials/linked")).unwrap();
        assert!(is_managed_deletable_path(&item, &settings));
        std::fs::remove_dir_all(&item).unwrap();
        assert!(mine.join("photos/keep.txt").is_file());

        // A copy whose collection is a link into a real Steam library.
        let steam = root.join("real/steamapps/workshop/content/431960");
        std::fs::create_dir_all(steam.join("9")).unwrap();
        std::fs::write(root.join("real/libraryfolder.vdf"), "").unwrap();
        std::fs::remove_dir_all(&content).unwrap();
        symlink(&steam, &content).unwrap();
        assert!(!is_managed_deletable_path(&content.join("9"), &settings));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn web_pointer_input_toggle_round_trips_through_manager_settings() {
        let request: UiRequest = serde_json::from_str(
            r#"{"cmd":"saveSettings","target_fps":30,"master_volume":50,"muted":false,"pause_on_fullscreen":true,"pause_on_maximized":false,"pause_on_battery_saver":true,"high_perf_gpu":false,"allow_web_pointer_input":true,"extra_library_dirs":[]}"#,
        )
        .unwrap();
        let UiRequest::SaveSettings {
            allow_web_pointer_input,
            ..
        } = request
        else {
            panic!("not a saveSettings request");
        };
        assert_eq!(allow_web_pointer_input, Some(true));
        let settings = AppSettings {
            allow_web_pointer_input: allow_web_pointer_input.unwrap(),
            ..AppSettings::default()
        };
        let dto = UiSettingsDto::from(&settings);
        assert!(dto.allow_web_pointer_input);
        assert_eq!(
            serde_json::to_value(dto).unwrap()["allowWebPointerInput"],
            true
        );
    }

    #[test]
    fn web_redirect_toggle_round_trips_from_request_to_settings_file_and_back() {
        let request: UiRequest = serde_json::from_str(
            r#"{"cmd":"saveSettings","target_fps":30,"master_volume":50,"muted":false,"pause_on_fullscreen":true,"pause_on_maximized":false,"pause_on_battery_saver":true,"high_perf_gpu":false,"allow_web_redirects":true,"extra_library_dirs":[]}"#,
        )
        .unwrap();
        let UiRequest::SaveSettings {
            allow_web_redirects,
            ..
        } = request
        else {
            panic!("not a saveSettings request");
        };
        assert_eq!(allow_web_redirects, Some(true));

        let mut settings = AppSettings::default();
        assert!(!UiSettingsDto::from(&settings).allow_web_redirects);
        settings.allow_web_redirects = true;
        let path = std::env::temp_dir().join(format!(
            "frame-ui-redirect-setting-{}.json",
            std::process::id()
        ));
        settings.save(&path).unwrap();
        let loaded = AppSettings::load_or_default(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let dto = UiSettingsDto::from(&loaded);
        assert!(dto.allow_web_redirects);
        assert_eq!(
            serde_json::to_value(dto).unwrap()["allowWebRedirects"],
            true
        );
    }

    #[test]
    fn preview_urls_use_the_platform_origin() {
        let (full, thumb, animated) = format_preview_urls("wp_1", Path::new("missing.gif"));
        #[cfg(windows)]
        assert_eq!(full, "https://frameui.localhost/preview/wp_1");
        #[cfg(target_os = "linux")]
        assert_eq!(full, "frameui://localhost/preview/wp_1");
        assert_eq!(thumb, format!("{full}?mode=thumb"));
        assert!(animated);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn managed_deletable_path_blocks_linux_system_paths() {
        for path in ["/", "/etc", "/usr/bin", "/tmp/.."] {
            assert!(
                !is_managed_deletable_path(Path::new(path), &AppSettings::default()),
                "{path}"
            );
        }
    }

    #[test]
    fn managed_deletable_path_blocks_system_and_traversal_paths() {
        assert!(!is_managed_deletable_path(
            Path::new(r"C:\Windows"),
            &AppSettings::default()
        ));
        assert!(!is_managed_deletable_path(
            &crate::sources::external_downloads_dir(),
            &AppSettings::default()
        ));
        assert!(!is_managed_deletable_path(
            &crate::catalog::catalog_install_root(),
            &AppSettings::default()
        ));
        assert!(!is_managed_deletable_path(
            Path::new(r"C:\Program Files (x86)\Steam\steamapps\workshop\content\431960"),
            &AppSettings::default()
        ));
    }

    /// A monitor as `frame-desktop-host` reports it on Linux: each logical edge times its own
    /// scale.
    #[cfg(target_os = "linux")]
    fn scaled_monitor(name: &str, bounds: (i32, i32, i32, i32), dpi: u32) -> MonitorInfo {
        let bounds = frame_desktop_host::PixelRect::new(bounds.0, bounds.1, bounds.2, bounds.3);
        MonitorInfo {
            device_name: name.to_string(),
            handle: 0,
            bounds,
            work_area: bounds,
            dpi_x: dpi,
            dpi_y: dpi,
            is_primary: false,
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mixed_scales_are_mapped_where_the_desktop_puts_them() {
        // eDP-1 1920x1200 at 125%, HDMI-1 at 100%, DP-1 rotated at 100%.
        let laptop = [
            scaled_monitor("eDP-1", (0, 859, 1920, 2059), 120),
            scaled_monitor("HDMI-1", (1536, 687, 3456, 1767), 96),
            scaled_monitor("DP-1", (3456, 0, 4536, 1920), 96),
        ];
        assert_eq!(
            laptop.each_ref().map(desktop_rect),
            [
                (0, 687, 1536, 960),
                (1536, 687, 1920, 1080),
                (3456, 0, 1080, 1920)
            ]
        );
        // 2880x1800 at 200%, 1920x1080 at 100%, rotated 3840x2160 at 150%.
        let hidpi = [
            scaled_monitor("eDP-1", (0, 360, 2880, 2160), 192),
            scaled_monitor("HDMI-1", (1440, 0, 3360, 1080), 96),
            scaled_monitor("DP-1", (5040, 0, 7200, 3840), 144),
        ];
        assert_eq!(
            hidpi.each_ref().map(desktop_rect),
            [
                (0, 180, 1440, 900),
                (1440, 0, 1920, 1080),
                (3360, 0, 1440, 2560)
            ]
        );
        let items = build_monitor_items(&laptop, &AppSettings::default());
        assert_eq!((items[0].x, items[0].y), (0, 687));
        assert_eq!((items[0].width, items[0].height), (1920, 1200));
    }
}
