//! Persistent user configuration (`%APPDATA%\frame-rust\settings.json`) with atomic writes.
//!
//! Stores global engine preferences (FPS, audio volume/mute, pause policy, GPU preference,
//! extra library folders) alongside per-monitor wallpaper assignments and per-wallpaper
//! `project.json` user property overrides.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current configuration schema version.
pub const SETTINGS_SCHEMA_VERSION: u32 = 1;

/// Per-wallpaper playback audio override stored under `AppSettings::wallpaper_audio`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WallpaperAudioOverride {
    /// Mute this specific wallpaper's audio/music while keeping global audio unmuted.
    #[serde(default)]
    pub muted: bool,
    /// Optional per-wallpaper volume percentage (`0..=100`); `None` inherits `master_volume`.
    #[serde(default)]
    pub volume: Option<u8>,
}

/// Action to take when a specific Windows application (`.exe`) is in the foreground.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppRuleAction {
    /// Pause wallpaper rendering and audio while this app is focused.
    #[default]
    Pause,
    /// Keep wallpaper running even if this app is maximized or fullscreen.
    KeepRunning,
    /// Keep wallpaper rendering but mute its audio while this app is focused.
    Mute,
}

/// Per-application playback/audio rule (matched case-insensitively by `.exe` filename).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppRule {
    /// Executable basename (e.g. `"chrome.exe"`, `"obs64.exe"`, `"vlc.exe"`).
    pub exe_name: String,
    /// Rule behavior when this application is in the foreground.
    #[serde(default)]
    pub action: AppRuleAction,
}

fn default_alignment() -> String {
    "cover".to_string()
}

const fn default_playback_speed() -> f32 {
    1.0
}

const fn default_one() -> f32 {
    1.0
}

/// Per-wallpaper display alignment, playback speed, and color/tone adjustment overrides (#11).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WallpaperDisplayOverride {
    /// Aspect-ratio framing mode (`"cover"`, `"contain"`, `"stretch"`, `"center"`).
    #[serde(default = "default_alignment")]
    pub alignment: String,
    /// Playback / animation speed multiplier (`0.25..=2.0`, default `1.0`).
    #[serde(default = "default_playback_speed")]
    pub playback_speed: f32,
    /// Color saturation multiplier (`0.0..=2.0`, default `1.0`; `0.0` = grayscale).
    #[serde(default = "default_one")]
    pub saturation: f32,
    /// Hue rotation in degrees (`-180.0..=180.0`, default `0.0`).
    #[serde(default)]
    pub hue: f32,
    /// Brightness multiplier (`0.0..=2.0`, default `1.0`).
    #[serde(default = "default_one")]
    pub brightness: f32,
    /// Contrast multiplier (`0.0..=2.0`, default `1.0`).
    #[serde(default = "default_one")]
    pub contrast: f32,
    /// Gamma exponent (`0.25..=2.5`, default `1.0`; higher values brighten midtones).
    #[serde(default = "default_one")]
    pub gamma: f32,
}

impl Default for WallpaperDisplayOverride {
    fn default() -> Self {
        Self {
            alignment: default_alignment(),
            playback_speed: default_playback_speed(),
            saturation: 1.0,
            hue: 0.0,
            brightness: 1.0,
            contrast: 1.0,
            gamma: 1.0,
        }
    }
}

impl WallpaperDisplayOverride {
    /// Clamps all numeric fields to safe ranges and normalizes `alignment`.
    pub fn sanitize(&mut self) {
        self.alignment = normalize_alignment(&self.alignment);
        self.playback_speed = clamp_finite(self.playback_speed, 0.25, 2.0, 1.0);
        self.saturation = clamp_finite(self.saturation, 0.0, 2.0, 1.0);
        self.hue = clamp_finite(self.hue, -180.0, 180.0, 0.0);
        self.brightness = clamp_finite(self.brightness, 0.0, 2.0, 1.0);
        self.contrast = clamp_finite(self.contrast, 0.0, 2.0, 1.0);
        self.gamma = clamp_finite(self.gamma, 0.25, 2.5, 1.0);
    }

    /// Returns `true` when any color or tone adjustment differs from neutral identity.
    #[must_use]
    pub fn has_color_adjustments(&self) -> bool {
        (self.saturation - 1.0).abs() > 1e-3
            || self.hue.abs() > 0.1
            || (self.brightness - 1.0).abs() > 1e-3
            || (self.contrast - 1.0).abs() > 1e-3
            || (self.gamma - 1.0).abs() > 1e-3
    }

    /// Builds a hardware-accelerated CSS `filter` string for Web/Media wallpapers when
    /// any color/tone adjustment is active, or `None` when neutral.
    #[must_use]
    pub fn to_css_filter(&self) -> Option<String> {
        if !self.has_color_adjustments() {
            return None;
        }
        let mut parts: Vec<String> = Vec::with_capacity(5);
        // CSS has no direct `gamma()` primitive; fold midtone gamma gently into brightness/contrast
        // approximation while keeping exact CSS `brightness`/`contrast`/`saturate`/`hue-rotate`.
        let eff_brightness = (self.brightness * self.gamma.powf(0.45)).clamp(0.0, 3.0);
        if (eff_brightness - 1.0).abs() > 1e-3 {
            parts.push(format!("brightness({eff_brightness:.3})"));
        }
        if (self.contrast - 1.0).abs() > 1e-3 {
            parts.push(format!("contrast({:.3})", self.contrast.clamp(0.0, 2.0)));
        }
        if (self.saturation - 1.0).abs() > 1e-3 {
            parts.push(format!("saturate({:.3})", self.saturation.clamp(0.0, 2.0)));
        }
        if self.hue.abs() > 0.1 {
            parts.push(format!(
                "hue-rotate({:.1}deg)",
                self.hue.clamp(-180.0, 180.0)
            ));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

fn clamp_finite(val: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        fallback
    }
}

/// User-defined named wallpaper playlist for automatic rotation and Next Wallpaper shortcuts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NamedPlaylist {
    /// Stable unique playlist identifier.
    pub id: String,
    /// User-visible playlist name.
    pub name: String,
    /// Normalized wallpaper keys (`normalize_wallpaper_key`) belonging to this playlist.
    #[serde(default)]
    pub items: Vec<String>,
}

/// Wallpaper assignment and per-wallpaper user property overrides for one display.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MonitorWallpaperAssignment {
    /// Directory (or direct entry file) of the assigned wallpaper.
    pub wallpaper_path: PathBuf,
    /// Optional user overrides for `project.json` `general.properties` (key -> JSON value).
    #[serde(default)]
    pub property_overrides: BTreeMap<String, Value>,
}

fn default_true() -> bool {
    true
}

fn default_music_source_filter() -> String {
    "all".to_string()
}

fn default_music_visualizer_style() -> String {
    "bars".to_string()
}

fn default_music_backdrop_style() -> String {
    "blur".to_string()
}

/// Persistent preferences for the built-in native `wgpu` Now Playing / Music wallpaper.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MusicWallpaperConfig {
    /// OS media session filter: `"all"`, `"spotify"`, or `"apple_music"`.
    #[serde(default = "default_music_source_filter")]
    pub source_filter: String,
    /// Enable live WASAPI loopback FFT audio visualizer (`false` stops audio capture completely).
    #[serde(default = "default_true")]
    pub visualizer_enabled: bool,
    /// Audio visualizer style: `"bars"`, `"mirror"`, or `"wave"`.
    #[serde(default = "default_music_visualizer_style")]
    pub visualizer_style: String,
    /// Backdrop rendering style: `"blur"`, `"gradient"`, or `"minimal"`.
    #[serde(default = "default_music_backdrop_style")]
    pub backdrop_style: String,
    /// Render the framed SMTC album cover card (or procedural disc emblem when absent).
    #[serde(default = "default_true")]
    pub show_album_art: bool,
    /// Render track title, artist, and source badge.
    #[serde(default = "default_true")]
    pub show_track_info: bool,
    /// Render timeline progress bar and timestamps.
    #[serde(default = "default_true")]
    pub show_progress: bool,
    /// Ignore web browser sessions (e.g. Brave / Chrome YouTube) when `source_filter == "all"`.
    #[serde(default)]
    pub exclude_browsers: bool,
    /// Render clickable Prev / Play-Pause / Next transport buttons on the desktop.
    #[serde(default = "default_true")]
    pub show_controls: bool,
}

impl Default for MusicWallpaperConfig {
    fn default() -> Self {
        Self {
            source_filter: default_music_source_filter(),
            visualizer_enabled: true,
            visualizer_style: default_music_visualizer_style(),
            backdrop_style: default_music_backdrop_style(),
            show_album_art: true,
            show_track_info: true,
            show_progress: true,
            exclude_browsers: false,
            show_controls: true,
        }
    }
}

impl MusicWallpaperConfig {
    /// Normalizes string fields to supported canonical identifiers.
    pub fn sanitize(&mut self) {
        self.source_filter = match self.source_filter.trim().to_ascii_lowercase().as_str() {
            "spotify" => "spotify".to_string(),
            "apple_music" | "apple-music" | "applemusic" | "apple" | "itunes" => {
                "apple_music".to_string()
            }
            _ => "all".to_string(),
        };
        self.visualizer_style = match self.visualizer_style.trim().to_ascii_lowercase().as_str() {
            "mirror" | "mirrored" => "mirror".to_string(),
            "wave" | "waveform" => "wave".to_string(),
            _ => "bars".to_string(),
        };
        self.backdrop_style = match self.backdrop_style.trim().to_ascii_lowercase().as_str() {
            "gradient" | "mesh" => "gradient".to_string(),
            "minimal" | "dark" => "minimal".to_string(),
            _ => "blur".to_string(),
        };
    }
}

/// Top-level persistent `frame-rust` configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    /// Schema version for forward migrations.
    pub version: u32,
    /// UI language code (`"auto"` on first launch, then `"en"`, `"zh-CN"`, or `"tr"`).
    pub language: String,
    /// Quality preset identifier (`"low"`, `"medium"`, `"high"`, `"ultra"`, or `"custom"`).
    pub quality_preset: String,
    /// Target live wallpaper framerate (`1..=240`, default `30`).
    pub target_fps: u32,
    /// Off-screen render resolution scale percentage (`50`, `75`, or `100`, default `100`).
    pub render_scale_percent: u8,
    /// Particle density / count percentage (`25..=100`, default `100`).
    pub particle_density_percent: u8,
    /// Enable scene post-processing bloom (`general.bloom`, default `true`).
    pub bloom_enabled: bool,
    /// Real-time 3D shadow map quality (`"off"`, `"medium"`, or `"high"`, default `"high"`).
    pub shadow_quality: String,
    /// Enable planar 3D floor reflections (`_rt_Reflection`, default `true`).
    pub reflections_enabled: bool,
    /// Enable on-demand half-res 3D screen-space ambient occlusion (`SCENESSAO`, default `true`).
    pub ssao_enabled: bool,
    /// Master volume percentage (`0..=100`, default `100`).
    pub master_volume: u8,
    /// Global audio mute toggle (default `false`).
    pub muted: bool,
    /// Pause rendering and sound when a fullscreen application covers a monitor.
    pub pause_on_fullscreen: bool,
    /// Pause rendering and sound when a maximized window covers a monitor.
    pub pause_on_maximized: bool,
    /// Pause when Windows Battery Saver is active.
    pub pause_on_battery_saver: bool,
    /// Pause whenever running on laptop battery power (`ACLineStatus == 0`), even without Battery Saver.
    pub pause_on_battery: bool,
    /// Unload scene GPU resources (`wgpu` textures, render targets, swapchain) after 2s of pause
    /// to return VRAM to idle for fullscreen games ("Stop (free memory)" mode, issue #27).
    #[serde(default)]
    pub pause_free_memory: bool,
    /// Automatically mute wallpaper audio whenever another application is actively playing sound.
    pub mute_on_other_audio: bool,
    /// Multi-monitor layout mode (`"per_monitor"`, `"clone"`, or `"span"`).
    pub display_mode: String,
    /// Persistent default target monitor scope (`"default"` for All Displays, or a Windows
    /// display device name such as `\\.\DISPLAY1`).
    pub default_monitor: String,
    /// Enable system-wide global hotkeys (`Ctrl+Alt+P` pause, `Ctrl+Alt+M` mute, `Ctrl+Alt+N` next).
    pub global_hotkeys_enabled: bool,
    /// Per-application foreground rules (e.g., `Pause`, `KeepRunning`, `Mute` by `.exe` name).
    #[serde(default)]
    pub app_rules: Vec<AppRule>,
    /// Prefer high-performance discrete GPU instead of `LowPower` iGPU (default `false`).
    pub high_perf_gpu: bool,
    /// Minimize UI window to system tray instead of exiting when clicking Close (`X`, default `true`).
    pub close_to_tray: bool,
    /// Launch `frame-ui --minimized` automatically when signing into Windows (default `false`).
    pub start_with_windows: bool,
    /// Match the static Windows desktop wallpaper to a still of the active live wallpaper
    /// (per-monitor via `IDesktopWallpaper`, restoring the original when disabled; default `false`).
    #[serde(default)]
    pub sync_windows_wallpaper: bool,
    /// Match the Windows lock screen image to a still of the active live wallpaper
    /// (via `Windows.System.UserProfile.LockScreen`, restoring the original when disabled; default `false`).
    #[serde(default)]
    pub sync_windows_lockscreen: bool,
    /// Automatically check GitHub Releases for newer `frame-rust` versions on startup (default `true`).
    pub check_for_updates: bool,
    /// Whether the user has completed or skipped the first-run setup wizard.
    pub onboarding_completed: bool,
    /// Whether the user has dismissed the Steam Workshop first-visit info guide.
    pub workshop_notice_dismissed: bool,
    /// Automatic playlist wallpaper rotation interval in minutes (`0` = disabled).
    pub playlist_interval_minutes: u32,
    /// Rotate only through Favorite wallpapers when playlist auto-cycle is enabled.
    pub playlist_favorites_only: bool,
    /// Pick next playlist wallpaper randomly instead of sequentially.
    pub playlist_shuffle: bool,
    /// Favorite wallpaper normalized keys (`normalize_wallpaper_key`).
    #[serde(default)]
    pub favorites: Vec<String>,
    /// Optional manual override for Wallpaper Engine's `assets/` directory.
    pub we_assets_override: Option<PathBuf>,
    /// Additional user wallpaper folders scanned alongside Steam Workshop.
    pub extra_library_dirs: Vec<PathBuf>,
    /// Standalone external wallpaper files/folders imported directly by the user
    /// (`.mp4`, `.mkv`, `.webm`, `.gif`, `.png`, `.jpg`, `.html`, `.exe`, `scene.pkg`).
    #[serde(default)]
    pub imported_wallpapers: Vec<PathBuf>,
    /// Per-monitor wallpaper assignments keyed by Windows display device name
    /// (e.g. `\\.\DISPLAY1`) or `"default"` fallback.
    pub monitors: BTreeMap<String, MonitorWallpaperAssignment>,
    /// Persistent per-wallpaper user property overrides keyed by normalized wallpaper path
    /// (lowercase forward-slash path) so customizations survive switching between wallpapers.
    #[serde(default)]
    pub wallpaper_properties: BTreeMap<String, BTreeMap<String, Value>>,
    /// Persistent per-wallpaper playback audio overrides (mute & optional volume) keyed by
    /// normalized wallpaper path.
    #[serde(default)]
    pub wallpaper_audio: BTreeMap<String, WallpaperAudioOverride>,
    /// Persistent per-wallpaper alignment and playback speed overrides keyed by normalized path.
    #[serde(default)]
    pub wallpaper_display: BTreeMap<String, WallpaperDisplayOverride>,
    /// Custom user-created named wallpaper playlists.
    #[serde(default)]
    pub playlists: Vec<NamedPlaylist>,
    /// Currently selected named playlist ID used for rotation and Next Wallpaper (if any).
    #[serde(default)]
    pub active_playlist_id: Option<String>,
    /// Persistent toggles for the built-in Now Playing / Music wallpaper mode.
    #[serde(default)]
    pub music: MusicWallpaperConfig,
    /// Windows screen saver options.
    #[serde(default)]
    pub screensaver: ScreensaverConfig,
}

/// Windows screen saver options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreensaverConfig {
    /// Whether frame-rust is the current user's Windows screen saver.
    pub enabled: bool,
    /// Idle minutes before Windows starts it (`1..=999`, default `10`).
    pub timeout_minutes: u32,
    /// Wallpaper to show; `None` uses the desktop's wallpaper.
    pub wallpaper_path: Option<PathBuf>,
    /// Keep the screen saver silent (default `true`).
    pub muted: bool,
}

impl Default for ScreensaverConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout_minutes: 10,
            wallpaper_path: None,
            muted: true,
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_SCHEMA_VERSION,
            language: "auto".to_string(),
            quality_preset: "high".to_string(),
            target_fps: 30,
            render_scale_percent: 100,
            particle_density_percent: 100,
            bloom_enabled: true,
            shadow_quality: "high".to_string(),
            reflections_enabled: true,
            ssao_enabled: true,
            master_volume: 100,
            muted: false,
            pause_on_fullscreen: true,
            pause_on_maximized: true,
            pause_on_battery_saver: true,
            pause_on_battery: false,
            pause_free_memory: false,
            mute_on_other_audio: false,
            display_mode: "per_monitor".to_string(),
            default_monitor: "default".to_string(),
            global_hotkeys_enabled: true,
            app_rules: Vec::new(),
            high_perf_gpu: false,
            close_to_tray: true,
            start_with_windows: false,
            sync_windows_wallpaper: true,
            sync_windows_lockscreen: false,
            check_for_updates: true,
            onboarding_completed: false,
            workshop_notice_dismissed: false,
            playlist_interval_minutes: 0,
            playlist_favorites_only: false,
            playlist_shuffle: true,
            favorites: Vec::new(),
            we_assets_override: None,
            extra_library_dirs: Vec::new(),
            imported_wallpapers: Vec::new(),
            monitors: BTreeMap::new(),
            wallpaper_properties: BTreeMap::new(),
            wallpaper_audio: BTreeMap::new(),
            wallpaper_display: BTreeMap::new(),
            playlists: Vec::new(),
            active_playlist_id: None,
            music: MusicWallpaperConfig::default(),
            screensaver: ScreensaverConfig::default(),
        }
    }
}

impl AppSettings {
    /// Returns the default per-user configuration path.
    #[must_use]
    #[cfg(not(target_os = "linux"))]
    pub fn default_path() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.trim().is_empty()
        {
            return PathBuf::from(appdata)
                .join("frame-rust")
                .join("settings.json");
        }
        PathBuf::from("frame-rust-settings.json")
    }

    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn default_path() -> PathBuf {
        crate::linux_paths::config_home()
            .map(|p| p.join("frame-rust/settings.json"))
            .unwrap_or_else(|| PathBuf::from("frame-rust-settings.json"))
    }

    /// Loads settings from `path`, returning [`Self::default`] if the file does not exist yet.
    pub fn load_or_default(path: &Path) -> Result<Self, String> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .map_err(|e| format!("failed to read settings `{}`: {e}", path.display()))?;
        let mut parsed: Self = serde_json::from_str(&raw)
            .map_err(|e| format!("failed to parse settings `{}`: {e}", path.display()))?;
        parsed.sanitize();
        Ok(parsed)
    }

    /// Serializes these settings as pretty-printed JSON.
    pub fn to_pretty_json(&self) -> Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| format!("failed to serialize settings: {e}"))
    }

    /// Saves settings atomically (`write .tmp` -> `rename`) so a crash never leaves half-written JSON.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config dir `{}`: {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize settings: {e}"))?;
        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, json).map_err(|e| {
            format!(
                "failed to write temp settings `{}`: {e}",
                tmp_path.display()
            )
        })?;
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp_path, path)
            .map_err(|e| format!("failed to commit settings `{}`: {e}", path.display()))?;
        Ok(())
    }

    /// Resolves the persistent global default monitor scope (`"default"` for All Displays,
    /// or a specific Windows display device name like `\\.\DISPLAY1`).
    #[must_use]
    pub fn resolved_default_monitor(&self) -> &str {
        let trimmed = self.default_monitor.trim();
        if trimmed.is_empty() {
            "default"
        } else {
            trimmed
        }
    }

    /// Assigns `wallpaper_path` to `monitor_key` (e.g. `\\.\DISPLAY1` or `"default"`), preserving
    /// existing property overrides if the same wallpaper is re-assigned.
    pub fn set_monitor_wallpaper(
        &mut self,
        monitor_key: impl Into<String>,
        wallpaper_path: PathBuf,
    ) {
        let key = monitor_key.into();
        let entry = self.monitors.entry(key).or_default();
        if entry.wallpaper_path != wallpaper_path {
            entry.wallpaper_path = wallpaper_path;
            entry.property_overrides.clear();
        }
    }

    /// Resolves the assignment for `monitor_device`, falling back to `"default"`.
    #[must_use]
    pub fn assignment_for_monitor(
        &self,
        monitor_device: &str,
    ) -> Option<&MonitorWallpaperAssignment> {
        self.monitors
            .get(monitor_device)
            .or_else(|| self.monitors.get("default"))
    }

    /// Returns merged user property overrides for `wallpaper_path` (checking both
    /// `wallpaper_properties` and any matching monitor assignment).
    #[must_use]
    pub fn property_overrides_for_path(&self, wallpaper_path: &Path) -> BTreeMap<String, Value> {
        let key = normalize_wallpaper_key(wallpaper_path);
        let mut merged = BTreeMap::new();
        for assignment in self.monitors.values() {
            if normalize_wallpaper_key(&assignment.wallpaper_path) == key {
                for (k, v) in &assignment.property_overrides {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        if let Some(saved) = self.wallpaper_properties.get(&key) {
            for (k, v) in saved {
                merged.insert(k.clone(), v.clone());
            }
        }
        merged
    }

    /// Saves per-wallpaper property overrides for `wallpaper_path` and mirrors them onto
    /// any monitor currently assigned to that wallpaper.
    pub fn set_property_overrides_for_path(
        &mut self,
        wallpaper_path: &Path,
        overrides: BTreeMap<String, Value>,
    ) {
        let key = normalize_wallpaper_key(wallpaper_path);
        if overrides.is_empty() {
            self.wallpaper_properties.remove(&key);
        } else {
            self.wallpaper_properties
                .insert(key.clone(), overrides.clone());
        }
        for assignment in self.monitors.values_mut() {
            if normalize_wallpaper_key(&assignment.wallpaper_path) == key {
                assignment.property_overrides = overrides.clone();
            }
        }
    }

    /// Returns the saved per-wallpaper audio override for `wallpaper_path` (default unmuted / inherit volume).
    #[must_use]
    pub fn audio_override_for_path(&self, wallpaper_path: &Path) -> WallpaperAudioOverride {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.wallpaper_audio.get(&key).cloned().unwrap_or_default()
    }

    /// Saves per-wallpaper audio mute and optional volume override for `wallpaper_path`.
    pub fn set_audio_override_for_path(
        &mut self,
        wallpaper_path: &Path,
        muted: bool,
        volume: Option<u8>,
    ) {
        let key = normalize_wallpaper_key(wallpaper_path);
        let clamped_vol = volume.map(|v| v.min(100));
        if !muted && clamped_vol.is_none() {
            self.wallpaper_audio.remove(&key);
        } else {
            self.wallpaper_audio.insert(
                key,
                WallpaperAudioOverride {
                    muted,
                    volume: clamped_vol,
                },
            );
        }
    }

    /// Resolves effective `(volume_0_to_100, muted)` for `wallpaper_path`, merging global and
    /// per-wallpaper audio settings.
    #[must_use]
    pub fn effective_audio_for_path(&self, wallpaper_path: &Path) -> (u8, bool) {
        let ov = self.audio_override_for_path(wallpaper_path);
        let eff_vol = ov.volume.unwrap_or(self.master_volume).min(100);
        let eff_muted = self.muted || ov.muted || eff_vol == 0;
        (eff_vol, eff_muted)
    }

    /// Returns the saved per-wallpaper alignment & playback speed override (default `cover`, `1.0`).
    #[must_use]
    pub fn display_override_for_path(&self, wallpaper_path: &Path) -> WallpaperDisplayOverride {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.wallpaper_display
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the saved per-wallpaper display override only if the user explicitly configured one.
    #[must_use]
    pub fn explicit_display_override_for_path(
        &self,
        wallpaper_path: &Path,
    ) -> Option<WallpaperDisplayOverride> {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.wallpaper_display.get(&key).cloned()
    }

    /// Saves per-wallpaper alignment (`"cover"|"contain"|"stretch"|"center"`) and playback speed
    /// (`0.25..=2.0`) override while preserving any saved color/tone adjustments.
    pub fn set_display_override_for_path(
        &mut self,
        wallpaper_path: &Path,
        alignment: &str,
        playback_speed: f32,
    ) {
        let key = normalize_wallpaper_key(wallpaper_path);
        let mut entry = self
            .wallpaper_display
            .get(&key)
            .cloned()
            .unwrap_or_default();
        entry.alignment = alignment.to_string();
        entry.playback_speed = playback_speed;
        entry.sanitize();
        self.wallpaper_display.insert(key, entry);
    }

    /// Saves the complete per-wallpaper display & color/tone override.
    pub fn set_full_display_override_for_path(
        &mut self,
        wallpaper_path: &Path,
        mut override_val: WallpaperDisplayOverride,
    ) {
        let key = normalize_wallpaper_key(wallpaper_path);
        override_val.sanitize();
        self.wallpaper_display.insert(key, override_val);
    }

    /// Toggles `wallpaper_path` in the persistent favorites list and returns the new favorite state.
    pub fn toggle_favorite(&mut self, wallpaper_path: &Path) -> bool {
        let key = normalize_wallpaper_key(wallpaper_path);
        if let Some(pos) = self.favorites.iter().position(|k| k == &key) {
            self.favorites.remove(pos);
            false
        } else {
            self.favorites.push(key);
            true
        }
    }

    /// Returns `true` if `wallpaper_path` is marked as a favorite.
    #[must_use]
    pub fn is_favorite(&self, wallpaper_path: &Path) -> bool {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.favorites.iter().any(|k| k == &key)
    }

    /// Adds a standalone external wallpaper file or folder to `imported_wallpapers` (deduplicated).
    pub fn add_imported_wallpaper(&mut self, path: PathBuf) -> bool {
        let key = normalize_wallpaper_key(&path);
        if self
            .imported_wallpapers
            .iter()
            .any(|p| normalize_wallpaper_key(p) == key)
        {
            return false;
        }
        self.imported_wallpapers.push(path);
        true
    }

    /// Removes an imported external wallpaper entry by path.
    pub fn remove_imported_wallpaper(&mut self, path: &Path) -> bool {
        let key = normalize_wallpaper_key(path);
        let before = self.imported_wallpapers.len();
        self.imported_wallpapers
            .retain(|p| normalize_wallpaper_key(p) != key);
        self.imported_wallpapers.len() != before
    }

    /// Clamps numeric fields and normalizes quality/shadow strings into valid ranges.
    pub fn sanitize(&mut self) {
        let language = self.language.trim().to_ascii_lowercase();
        self.language = match language.as_str() {
            "auto" => "auto".to_string(),
            "zh-cn" | "zh_cn" | "zh" | "zh-hans" => "zh-CN".to_string(),
            "tr" | "tr-tr" | "tr_tr" => "tr".to_string(),
            _ => "en".to_string(),
        };
        self.target_fps = self.target_fps.clamp(1, 240);
        self.render_scale_percent = self.render_scale_percent.clamp(50, 100);
        self.particle_density_percent = self.particle_density_percent.clamp(25, 100);
        let qp = self.quality_preset.to_ascii_lowercase();
        self.quality_preset = match qp.as_str() {
            "low" | "medium" | "high" | "ultra" | "custom" => qp,
            _ => "high".to_string(),
        };
        let sq = self.shadow_quality.to_ascii_lowercase();
        self.shadow_quality = match sq.as_str() {
            "off" | "medium" | "high" => sq,
            _ => "high".to_string(),
        };
        self.master_volume = self.master_volume.min(100);
        for ov in self.wallpaper_audio.values_mut() {
            if let Some(v) = ov.volume.as_mut() {
                *v = (*v).min(100);
            }
        }
        let dm = self.display_mode.to_ascii_lowercase();
        self.display_mode = match dm.as_str() {
            "per_monitor" | "clone" | "span" => dm,
            _ => "per_monitor".to_string(),
        };
        for ov in self.wallpaper_display.values_mut() {
            ov.sanitize();
        }
        let mut seen_exes = std::collections::HashSet::new();
        let mut clean_rules = Vec::with_capacity(self.app_rules.len());
        for rule in self.app_rules.drain(..) {
            let exe = normalize_exe_name(&rule.exe_name);
            if !exe.is_empty() && seen_exes.insert(exe.clone()) {
                clean_rules.push(AppRule {
                    exe_name: exe,
                    action: rule.action,
                });
            }
        }
        self.app_rules = clean_rules;
        self.playlists
            .retain(|pl| !pl.id.trim().is_empty() && !pl.name.trim().is_empty());
        for pl in &mut self.playlists {
            pl.id = pl.id.trim().to_string();
            pl.name = pl.name.trim().to_string();
            let mut seen = std::collections::HashSet::new();
            pl.items.retain(|k| {
                let norm = normalize_playlist_item(k);
                !norm.is_empty() && seen.insert(norm)
            });
            for k in &mut pl.items {
                *k = normalize_playlist_item(k);
            }
        }
        if let Some(ref active_id) = self.active_playlist_id
            && !self.playlists.iter().any(|p| &p.id == active_id)
        {
            self.active_playlist_id = None;
        }
        let dm = self.default_monitor.trim().to_string();
        self.default_monitor = if dm.is_empty() {
            "default".to_string()
        } else {
            dm
        };
        if self.version == 0 {
            self.version = SETTINGS_SCHEMA_VERSION;
        }
        self.music.sanitize();
        self.screensaver.timeout_minutes = self.screensaver.timeout_minutes.clamp(1, 999);
    }
}

fn normalize_alignment(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "contain" | "fit" => "contain".to_string(),
        "stretch" => "stretch".to_string(),
        "center" | "unscaled" => "center".to_string(),
        _ => "cover".to_string(),
    }
}

fn normalize_exe_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let base = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase();
    if base.is_empty() {
        return String::new();
    }
    if base.ends_with(".exe") {
        base
    } else {
        format!("{base}.exe")
    }
}

fn normalize_playlist_item(path: &str) -> String {
    #[cfg(target_os = "linux")]
    {
        normalize_wallpaper_key(Path::new(path))
    }
    #[cfg(not(target_os = "linux"))]
    {
        path.trim().replace('\\', "/").to_ascii_lowercase()
    }
}

/// Normalizes a filesystem path into a lookup key, preserving native path casing on Linux.
#[must_use]
pub fn normalize_wallpaper_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(target_os = "linux")]
    {
        let trimmed = raw.trim_end_matches('/');
        if trimmed.is_empty() && raw.starts_with('/') {
            "/".to_string()
        } else {
            trimmed.to_string()
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let trimmed = raw.trim().trim_end_matches(['\\', '/']).replace('\\', "/");
        trimmed.to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn preserves_linux_wallpaper_path_identity() {
        let mut cfg = AppSettings::default();
        let upper = Path::new("/Wallpapers/Cat");
        let lower = Path::new("/Wallpapers/cat");
        cfg.set_audio_override_for_path(upper, true, Some(25));
        cfg.set_audio_override_for_path(lower, false, Some(75));
        assert_eq!(cfg.effective_audio_for_path(upper), (25, true));
        assert_eq!(cfg.effective_audio_for_path(lower), (75, false));
        assert_eq!(
            normalize_wallpaper_key(Path::new("/Wallpapers/ A\\B /")),
            "/Wallpapers/ A\\B "
        );
        assert_eq!(normalize_wallpaper_key(Path::new("/")), "/");
        cfg.playlists.push(NamedPlaylist {
            id: "test".into(),
            name: "Test".into(),
            items: vec![
                "/Wallpapers/Cat".into(),
                "/Wallpapers/cat".into(),
                "/Wallpapers/Cat".into(),
            ],
        });
        cfg.sanitize();
        assert_eq!(
            cfg.playlists[0].items,
            vec!["/Wallpapers/Cat", "/Wallpapers/cat"]
        );
    }

    #[test]
    fn round_trips_settings_atomically_and_clamps_invalid_values() {
        let tmp = std::env::temp_dir().join("frame_rust_settings_roundtrip_test.json");
        let _ = fs::remove_file(&tmp);

        let mut cfg = AppSettings {
            target_fps: 60,
            master_volume: 45,
            muted: false,
            default_monitor: r"\\.\DISPLAY1".to_string(),
            ..AppSettings::default()
        };
        cfg.set_monitor_wallpaper(r"\\.\DISPLAY1", PathBuf::from(r"C:\Wallpapers\cat"));
        cfg.monitors
            .get_mut(r"\\.\DISPLAY1")
            .unwrap()
            .property_overrides
            .insert("rain".to_string(), Value::Bool(false));

        cfg.save(&tmp).expect("atomic save");
        let loaded = AppSettings::load_or_default(&tmp).expect("load saved");
        assert_eq!(loaded, cfg);
        assert_eq!(
            loaded
                .assignment_for_monitor(r"\\.\DISPLAY1")
                .unwrap()
                .property_overrides
                .get("rain"),
            Some(&Value::Bool(false))
        );

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn per_wallpaper_audio_override_merges_with_global_settings() {
        let mut cfg = AppSettings {
            master_volume: 80,
            muted: false,
            ..AppSettings::default()
        };
        let wp = Path::new(r"C:\Wallpapers\music_cat");
        assert_eq!(cfg.effective_audio_for_path(wp), (80, false));

        cfg.set_audio_override_for_path(wp, true, Some(35));
        assert_eq!(cfg.effective_audio_for_path(wp), (35, true));

        cfg.set_audio_override_for_path(wp, false, Some(35));
        assert_eq!(cfg.effective_audio_for_path(wp), (35, false));

        cfg.muted = true;
        assert_eq!(cfg.effective_audio_for_path(wp), (35, true));

        cfg.set_audio_override_for_path(wp, false, None);
        assert!(cfg.wallpaper_audio.is_empty());
    }

    #[test]
    fn sanitizes_app_rules_display_overrides_and_playlists() {
        let mut cfg = AppSettings {
            display_mode: "SPAN".to_string(),
            pause_on_battery: true,
            mute_on_other_audio: true,
            app_rules: vec![
                AppRule {
                    exe_name: r"C:\Program Files\Chrome\Chrome.exe".to_string(),
                    action: AppRuleAction::KeepRunning,
                },
                AppRule {
                    exe_name: "chrome".to_string(),
                    action: AppRuleAction::Pause,
                },
                AppRule {
                    exe_name: "vlc".to_string(),
                    action: AppRuleAction::Mute,
                },
            ],
            playlists: vec![NamedPlaylist {
                id: "night".to_string(),
                name: "Night Chill".to_string(),
                items: vec![
                    r"C:\WP\A".to_string(),
                    "c:/wp/a".to_string(),
                    "c:/wp/b".to_string(),
                ],
            }],
            active_playlist_id: Some("missing".to_string()),
            ..AppSettings::default()
        };
        let wp = Path::new(r"C:\WP\A");
        cfg.set_display_override_for_path(wp, "fit", 3.5);
        cfg.sanitize();

        assert_eq!(cfg.display_mode, "span");
        assert_eq!(cfg.app_rules.len(), 2);
        assert_eq!(cfg.app_rules[0].exe_name, "chrome.exe");
        assert_eq!(cfg.app_rules[0].action, AppRuleAction::KeepRunning);
        assert_eq!(cfg.app_rules[1].exe_name, "vlc.exe");
        assert_eq!(cfg.app_rules[1].action, AppRuleAction::Mute);

        let disp = cfg.display_override_for_path(wp);
        assert_eq!(disp.alignment, "contain");
        assert!((disp.playback_speed - 2.0).abs() < 1e-5);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(cfg.playlists[0].items, vec!["c:/wp/a", "c:/wp/b"]);
        #[cfg(target_os = "linux")]
        assert_eq!(
            cfg.playlists[0].items,
            vec![r"C:\WP\A", "c:/wp/a", "c:/wp/b"]
        );
        assert!(cfg.active_playlist_id.is_none());

        cfg.set_display_override_for_path(wp, "cover", 1.0);
        let explicit = cfg.explicit_display_override_for_path(wp).unwrap();
        assert_eq!(explicit.alignment, "cover");
        assert!((explicit.playback_speed - 1.0).abs() < 1e-5);
    }

    #[test]
    fn old_settings_without_language_use_system_default_and_zh_cn_persists() {
        let legacy: AppSettings = serde_json::from_str(r#"{"target_fps": 45}"#).unwrap();
        assert_eq!(legacy.language, "auto");

        let mut cfg = AppSettings {
            language: "zh-cn".to_string(),
            ..AppSettings::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.language, "zh-CN");
        let roundtrip: AppSettings = serde_json::from_str(&cfg.to_pretty_json().unwrap()).unwrap();
        assert_eq!(roundtrip.language, "zh-CN");

        let mut tr_cfg = AppSettings {
            language: "tr-TR".to_string(),
            ..AppSettings::default()
        };
        tr_cfg.sanitize();
        assert_eq!(tr_cfg.language, "tr");
        let tr_roundtrip: AppSettings =
            serde_json::from_str(&tr_cfg.to_pretty_json().unwrap()).unwrap();
        assert_eq!(tr_roundtrip.language, "tr");

        let mut invalid = AppSettings {
            language: "français".to_string(),
            ..AppSettings::default()
        };
        invalid.sanitize();
        assert_eq!(invalid.language, "en");
    }

    #[test]
    fn music_config_defaults_backward_compat_and_sanitizes() {
        let legacy: AppSettings = serde_json::from_str(r#"{"target_fps": 30}"#).unwrap();
        assert_eq!(legacy.music, MusicWallpaperConfig::default());
        assert_eq!(legacy.music.source_filter, "all");
        assert!(legacy.music.visualizer_enabled);

        let mut cfg = AppSettings {
            music: MusicWallpaperConfig {
                source_filter: "apple-music".to_string(),
                visualizer_enabled: false,
                visualizer_style: "WAVEFORM".to_string(),
                backdrop_style: "unknown".to_string(),
                show_album_art: true,
                show_track_info: false,
                show_progress: true,
                exclude_browsers: true,
                show_controls: false,
            },
            ..AppSettings::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.music.source_filter, "apple_music");
        assert!(!cfg.music.visualizer_enabled);
        assert_eq!(cfg.music.visualizer_style, "wave");
        assert_eq!(cfg.music.backdrop_style, "blur");
    }
}
