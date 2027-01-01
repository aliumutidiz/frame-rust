//! Persistent user configuration (`%APPDATA%\frame-rust\settings.json`) with atomic writes.
//!
//! Stores global engine preferences (FPS, audio volume/mute, pause policy, GPU preference,
//! extra library folders) alongside per-monitor wallpaper assignments and per-wallpaper
//! `project.json` user property overrides.

use std::collections::{BTreeMap, BTreeSet};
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
    /// Music file played in a loop instead of the wallpaper's own sound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music_path: Option<PathBuf>,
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
    /// Mirror wallpaper horizontally (#93).
    #[serde(default)]
    pub flip_x: bool,
    /// Mirror wallpaper vertically (#93).
    #[serde(default)]
    pub flip_y: bool,
    /// Which part stays in view when `cover` cuts the picture: `0.0` its left edge, `1.0` its
    /// right edge, `0.5` the middle.
    #[serde(default = "default_middle")]
    pub position_x: f32,
    /// The same from the top (`0.0`) to the bottom (`1.0`).
    #[serde(default = "default_middle")]
    pub position_y: f32,
    /// How much closer than its alignment puts it the picture is shown: `1.0` (as it is) to
    /// `3.0`. What this leaves out can be chosen with `position_x` and `position_y`.
    #[serde(default = "default_one")]
    pub zoom: f32,
    /// A video stops on its last picture instead of looping: `Some(0)` after playing once,
    /// `Some(n)` after `n` seconds. `None` loops for ever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_after: Option<u32>,
}

fn default_middle() -> f32 {
    0.5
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
            flip_x: false,
            flip_y: false,
            position_x: 0.5,
            position_y: 0.5,
            zoom: 1.0,
            stop_after: None,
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
        self.position_x = clamp_finite(self.position_x, 0.0, 1.0, 0.5);
        self.position_y = clamp_finite(self.position_y, 0.0, 1.0, 0.5);
        self.zoom = clamp_finite(self.zoom, 1.0, 3.0, 1.0);
        self.stop_after = self.stop_after.map(|seconds| seconds.min(3600));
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

    /// Builds a CSS `transform` string for Web/Media wallpapers when horizontal or vertical
    /// flipping is enabled, or `None` when unflipped (#93).
    #[must_use]
    pub fn to_css_transform(&self) -> Option<String> {
        match (self.flip_x, self.flip_y) {
            (true, true) => Some("scale(-1, -1)".to_string()),
            (true, false) => Some("scaleX(-1)".to_string()),
            (false, true) => Some("scaleY(-1)".to_string()),
            (false, false) => None,
        }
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

/// Sentinel `MonitorPlaylistConfig::playlist_id` value disabling playlist rotation on a display.
pub const MONITOR_PLAYLIST_OFF: &str = "__off__";
/// Sentinel `MonitorPlaylistConfig::playlist_id` value forcing All Wallpapers (or Favorites) on a display.
pub const MONITOR_PLAYLIST_ALL: &str = "__all__";
/// In place of a playlist in a [`Shortcut`]: pause or resume (#325).
pub const SHORTCUT_PAUSE: &str = "__pause__";
/// In place of a playlist in a [`Shortcut`]: sound off or on.
pub const SHORTCUT_MUTE: &str = "__mute__";

/// Optional per-display playlist and auto-cycle interval override (#78).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct MonitorPlaylistConfig {
    /// Specific rotation source for this display:
    /// - `None`: inherit global `active_playlist_id` (or All/Favorites fallback)
    /// - `Some("__all__")`: rotate from All Wallpapers (or Favorites fallback)
    /// - `Some("__off__")`: disable rotation for this display
    /// - `Some("<playlist_id>")`: rotate strictly from that named playlist
    #[serde(alias = "playlist_id")]
    pub playlist_id: Option<String>,
    /// Optional per-display auto-cycle interval in minutes:
    /// - `None`: inherit global `playlist_interval_minutes`
    /// - `Some(0)`: disable automatic rotation for this display
    /// - `Some(1..=1440)`: rotate this display independently every N minutes
    #[serde(alias = "interval_minutes")]
    pub interval_minutes: Option<u32>,
}

impl MonitorPlaylistConfig {
    /// Returns `true` when both playlist and interval inherit global settings.
    #[must_use]
    pub fn is_inherit_all(&self) -> bool {
        self.playlist_id.is_none() && self.interval_minutes.is_none()
    }
}

/// Limits how long one wallpaper stays on an OLED display, whose pixels wear with what they show.
///
/// There is no agreed limit. Makers only ask to change a still picture often, so the default is
/// a careful half hour.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct OledCare {
    pub enabled: bool,
    /// Longest time one wallpaper stays, in minutes (`5..=1440`).
    pub max_minutes: u32,
    /// Device names of the displays that are not OLED.
    pub excluded_displays: BTreeSet<String>,
    /// What each display shows and since when. Kept in the settings so that a restart does not
    /// give a wallpaper its whole time again.
    pub shown: BTreeMap<String, ShownWallpaper>,
}

/// In place of a playlist in a [`PlaylistTime`]: the favorites.
pub const PLAYLIST_FAVORITES: &str = "__favorites__";

/// From when in the day a playlist plays.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistTime {
    /// Minutes since midnight.
    pub minute: u32,
    /// The id of a playlist or folder, [`MONITOR_PLAYLIST_ALL`] or [`PLAYLIST_FAVORITES`].
    pub playlist_id: String,
}

/// Playlists that follow the time of day (#318).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct DayPlaylists {
    pub enabled: bool,
    /// Each plays from its time until that of the next, the last one also after midnight. Sorted.
    pub times: Vec<PlaylistTime>,
    /// Which time was put into effect last. What the user picks after it stays until the next,
    /// also over a restart.
    pub applied: String,
}

impl DayPlaylists {
    /// The playlist that should play now, if that time was not put into effect yet. Marks it as
    /// done. `day` counts days, `minute` those since midnight.
    pub fn take_due(&mut self, day: i64, minute: u32) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let (began, time) = match self.times.iter().rfind(|t| t.minute <= minute) {
            Some(time) => (day, time),
            // Before the first of the day, the last one of yesterday goes on.
            None => (day - 1, self.times.last()?),
        };
        let key = format!("{began}|{}|{}", time.minute, time.playlist_id);
        if key == self.applied {
            return None;
        }
        let id = time.playlist_id.clone();
        self.applied = key;
        Some(id)
    }
}

/// The number of a day, one more for each. Only differences mean something.
#[must_use]
pub fn day_number(year: i64, month: i64, day: i64) -> i64 {
    // Years from March, so that a leap day is the last of its year.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    year * 365 + year / 4 - year / 100 + year / 400 + (month * 153 + 2) / 5 + day
}

/// A wallpaper on a display, for [`OledCare`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ShownWallpaper {
    /// Normalized key (`normalize_wallpaper_key`).
    pub wallpaper: String,
    /// Seconds since the Unix epoch.
    pub since: u64,
}

impl Default for OledCare {
    fn default() -> Self {
        Self {
            enabled: false,
            max_minutes: 30,
            excluded_displays: BTreeSet::new(),
            shown: BTreeMap::new(),
        }
    }
}

impl OledCare {
    /// Notes the wallpaper (normalized key) each display shows at `now`, in seconds since the
    /// Unix epoch, and returns the displays that had theirs for the longest time allowed. Their
    /// time starts again, so that one that cannot change is not returned each time.
    pub fn note_shown(&mut self, showing: &[(String, String)], now: u64) -> Vec<String> {
        self.shown
            .retain(|display, _| showing.iter().any(|(d, _)| d == display));
        let mut due = Vec::new();
        for (display, wallpaper) in showing {
            let shown = self.shown.entry(display.clone()).or_default();
            // A time in the future means that the clock was set back.
            if shown.wallpaper != *wallpaper || shown.since > now {
                *shown = ShownWallpaper {
                    wallpaper: wallpaper.clone(),
                    since: now,
                };
            } else if now - shown.since >= u64::from(self.max_minutes) * 60 {
                shown.since = now;
                due.push(display.clone());
            }
        }
        due
    }
}

/// Most shortcuts of one's own that are kept.
const MAX_SHORTCUTS: usize = 32;

/// A keyboard shortcut of the user's own, which shows a playlist or moves on (#275).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Shortcut {
    /// As [`parse_shortcut`] reads it, such as `Ctrl+Down`.
    pub keys: String,
    /// `None` for the next wallpaper, [`MONITOR_PLAYLIST_ALL`] for all wallpapers,
    /// [`SHORTCUT_PAUSE`], [`SHORTCUT_MUTE`], else the id of the playlist to show.
    pub playlist_id: Option<String>,
    /// Device name of the display it is for, `None` for all of them.
    pub monitor: Option<String>,
}

/// The keys of a [`Shortcut`], with the Windows virtual-key code of the one that is not a
/// modifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutKeys {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: u32,
}

/// Reads `Ctrl+Alt+K` and the like. `None` for keys that would take something every program
/// needs: a shortcut needs Ctrl or Alt, a letter or digit two modifiers (Ctrl+C is copy), and
/// `Alt+F4` and the app's own `Ctrl+Alt+P`, `M`, `N` and `R` are refused.
#[must_use]
pub fn parse_shortcut(text: &str) -> Option<ShortcutKeys> {
    let (mut ctrl, mut alt, mut shift, mut key) = (false, false, false, None);
    for part in text.split('+') {
        let modifier = match part {
            "Ctrl" => &mut ctrl,
            "Alt" => &mut alt,
            "Shift" => &mut shift,
            _ if key.is_none() => {
                key = Some((part, virtual_key(part)?));
                continue;
            }
            _ => return None,
        };
        if std::mem::replace(modifier, true) {
            return None;
        }
    }
    let (name, key) = key?;
    let typed = name.len() == 1;
    let modifiers = usize::from(ctrl) + usize::from(alt) + usize::from(shift);
    let own = ctrl && alt && (matches!(name, "R") || (!shift && matches!(name, "P" | "M" | "N")));
    let taken = own || (alt && !ctrl && name == "F4");
    (!taken && (ctrl || alt) && (!typed || modifiers >= 2)).then_some(ShortcutKeys {
        ctrl,
        alt,
        shift,
        key,
    })
}

fn virtual_key(name: &str) -> Option<u32> {
    let one =
        |byte: u8| (byte.is_ascii_uppercase() || byte.is_ascii_digit()).then_some(u32::from(byte));
    let numbered = |prefix: &str, first: u32, range: std::ops::RangeInclusive<u32>| {
        let number: u32 = name.strip_prefix(prefix)?.parse().ok()?;
        range
            .contains(&number)
            .then(|| first + number - range.start())
    };
    match name {
        "PageUp" => Some(0x21),
        "PageDown" => Some(0x22),
        "End" => Some(0x23),
        "Home" => Some(0x24),
        "Left" => Some(0x25),
        "Up" => Some(0x26),
        "Right" => Some(0x27),
        "Down" => Some(0x28),
        "Insert" => Some(0x2D),
        _ if name.len() == 1 => one(name.as_bytes()[0]),
        _ => numbered("Num", 0x60, 0..=9).or_else(|| numbered("F", 0x70, 1..=24)),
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
    /// Enable the visualizer. Audio-reactive scenes can also request loopback capture.
    #[serde(default = "default_true")]
    pub visualizer_enabled: bool,
    /// Audio visualizer style: `"bars"`, `"mirror"`, or `"wave"`.
    #[serde(default = "default_music_visualizer_style")]
    pub visualizer_style: String,
    /// Backdrop rendering style: `"blur"`, `"gradient"`, or `"minimal"`.
    #[serde(default = "default_music_backdrop_style")]
    pub backdrop_style: String,
    /// Local picture shown behind the Music overlay.
    pub background_path: Option<String>,
    /// Project directory of the Wallpaper Engine scene shown behind Music.
    pub background_wallpaper_path: Option<String>,
    /// Blur radius in pixels of a picture 1920 wide.
    pub background_blur: u8,
    /// Background brightness percentage.
    pub background_brightness: u8,
    /// Opacity over the built-in background, in percent.
    pub background_opacity: u8,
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
    /// Opt-in lookup for higher-resolution album covers via Apple iTunes Search API.
    /// Sends the song's title and artist to Apple when enabled (default: `false`).
    #[serde(default)]
    pub fetch_hd_covers: bool,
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
            background_path: None,
            background_wallpaper_path: None,
            background_blur: 0,
            background_brightness: 75,
            background_opacity: 100,
            show_album_art: true,
            show_track_info: true,
            show_progress: true,
            exclude_browsers: false,
            fetch_hd_covers: false,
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
        self.background_blur = self.background_blur.min(24);
        self.background_brightness = self.background_brightness.min(150);
        self.background_opacity = self.background_opacity.min(100);
        if self
            .background_wallpaper_path
            .as_deref()
            .is_some_and(|p| p.trim().is_empty())
        {
            self.background_wallpaper_path = None;
        }
        if self.background_wallpaper_path.is_some() {
            self.background_path = None;
        }
        self.backdrop_style = match self.backdrop_style.trim().to_ascii_lowercase().as_str() {
            "gradient" | "mesh" => "gradient".to_string(),
            "minimal" | "dark" => "minimal".to_string(),
            _ => "blur".to_string(),
        };
    }
}

fn yes() -> bool {
    true
}

/// Top-level persistent `frame-rust` configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppSettings {
    /// Schema version for forward migrations.
    pub version: u32,
    /// UI language code (`"auto"` on first launch, then `"en"`, `"zh-CN"`, `"zh-TW"`, `"tr"`, `"es"`, `"ar"`, `"fa"`, `"fr"`, or `"ru"`).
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
    /// Pause while any application has the focus, whatever the size of its window (not on KDE Plasma).
    #[serde(default)]
    pub pause_on_focus: bool,
    /// Let a window that pauses one display pause the others too (not on KDE Plasma).
    #[serde(default)]
    pub pause_all_displays: bool,
    /// Pause when Windows Battery Saver is active.
    pub pause_on_battery_saver: bool,
    /// Pause while Windows 11's Energy Saver is on (Windows only, off by default).
    #[serde(default)]
    pub pause_on_energy_saver: bool,
    /// Pause whenever running on laptop battery power (`ACLineStatus == 0`), even without Battery Saver.
    pub pause_on_battery: bool,
    /// Unload scene GPU resources (`wgpu` textures, render targets, swapchain) after 2s of pause
    /// to return VRAM to idle for fullscreen games ("Stop (free memory)" mode, issue #27).
    #[serde(default)]
    pub pause_free_memory: bool,
    /// Keep the last picture of the wallpapers in use on disk as well, to show it while they load
    /// when the app starts. Does nothing without `pause_free_memory`.
    #[serde(default)]
    pub wallpaper_cache: bool,
    /// Fade from the previous wallpaper to the new one instead of cutting (Windows only).
    #[serde(default = "yes")]
    pub smooth_transition: bool,
    /// Automatically mute wallpaper audio whenever another application is actively playing sound.
    pub mute_on_other_audio: bool,
    /// Silence wallpapers while a fullscreen application is open on any monitor.
    #[serde(default)]
    pub mute_on_fullscreen: bool,
    /// Silence wallpapers while a maximized window is open on any monitor.
    #[serde(default)]
    pub mute_on_maximized: bool,
    /// Play again behind such a window once no application has played for this many minutes
    /// (`0` = stay silent, the default).
    #[serde(default)]
    pub resume_audio_minutes: u32,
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
    /// Let web wallpapers redirect themselves to an `https://` website (default `false`). Only the
    /// Linux web host reads this; it is omitted from the settings file while `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_web_redirects: bool,
    /// Permit native mouse input on exposed layer-shell web wallpaper windows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_web_pointer_input: bool,
    /// Minimize UI window to system tray instead of exiting when clicking Close (`X`, default `true`).
    pub close_to_tray: bool,
    /// Decode a video once when every display shows it (experimental, Windows only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub single_decode_clone: bool,
    /// Set by Stop: the assignments are kept, but nothing starts by itself until a wallpaper
    /// is chosen again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wallpapers_stopped: bool,
    /// Hide the desktop icons after this many idle minutes (`0` = never, the default).
    #[serde(default)]
    pub hide_desktop_icons_minutes: u32,
    /// Hide the taskbar along with the icons (#322).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hide_taskbar_when_idle: bool,
    /// Scenes do not move with the mouse (#326).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parallax_off: bool,
    /// Scenes and web pages do not hear what the computer plays (#326).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sound_reaction_off: bool,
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
    /// The Widgets tab was pointed out, or opened. It is done once, in 3.7 only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub widgets_tab_seen: bool,
    /// Automatic playlist wallpaper rotation interval in minutes (`0` = disabled).
    pub playlist_interval_minutes: u32,
    /// Rotate only through Favorite wallpapers when playlist auto-cycle is enabled.
    pub playlist_favorites_only: bool,
    /// Show the wallpapers of a playlist in random order, each once before one comes again.
    pub playlist_shuffle: bool,
    /// Favorite wallpaper normalized keys (`normalize_wallpaper_key`).
    #[serde(default)]
    pub favorites: Vec<String>,
    /// Normalized keys (`normalize_wallpaper_key`) of library wallpapers hidden by the user (#77).
    #[serde(default)]
    pub hidden_wallpapers: Vec<String>,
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
    /// The monitors (device paths) that had each display name, as Windows can swap the names at
    /// the next boot. See [`Self::follow_displays`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub display_ids: BTreeMap<String, Vec<String>>,
    /// What a monitor without an entry in `monitors` shows: the all-displays wallpaper from
    /// before one display was given its own. Covers monitors that are plugged in later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_monitors: Option<MonitorWallpaperAssignment>,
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
    /// Folders the user sorts the library into. Same shape as a playlist, but only for browsing:
    /// the files stay where they are and nothing rotates through them.
    #[serde(default)]
    pub library_folders: Vec<NamedPlaylist>,
    /// Keyboard shortcuts of the user's own, held while global shortcuts are on.
    #[serde(default)]
    pub shortcuts: Vec<Shortcut>,
    /// `http://host:port` of the proxy YouTube is reached through, empty for none.
    #[serde(default)]
    pub youtube_proxy: String,
    /// Link of the Steam profile whose favorites can be imported, empty for none.
    #[serde(default)]
    pub steam_profile: String,
    /// Alignment of pictures and videos that have none of their own.
    #[serde(default = "default_alignment")]
    pub default_alignment: String,
    /// Move every rotating display on to its next wallpaper when the app starts.
    #[serde(default)]
    pub playlist_change_on_start: bool,
    /// Leave wallpapers that are in a folder out of the "All" view, as Wallpaper Engine does.
    #[serde(default)]
    pub hide_foldered_in_all: bool,
    /// Leave the wallpapers that come with Wallpaper Engine out of the library.
    #[serde(default)]
    pub hide_we_presets: bool,
    /// Currently selected named playlist ID used for rotation and Next Wallpaper (if any).
    #[serde(default)]
    pub active_playlist_id: Option<String>,
    /// Optional per-display playlist and interval overrides keyed by display device name (#78).
    #[serde(default)]
    pub monitor_playlists: BTreeMap<String, MonitorPlaylistConfig>,
    /// Longest time one wallpaper stays on an OLED display.
    #[serde(default)]
    pub oled_care: OledCare,
    /// Playlists that follow the time of day.
    #[serde(default)]
    pub day_playlists: DayPlaylists,
    /// Persistent toggles for the built-in Now Playing / Music wallpaper mode.
    #[serde(default)]
    pub music: MusicWallpaperConfig,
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
            pause_on_focus: false,
            pause_all_displays: false,
            pause_on_battery_saver: true,
            pause_on_energy_saver: false,
            pause_on_battery: false,
            pause_free_memory: false,
            wallpaper_cache: false,
            smooth_transition: true,
            mute_on_other_audio: false,
            mute_on_fullscreen: false,
            mute_on_maximized: false,
            resume_audio_minutes: 0,
            display_mode: "per_monitor".to_string(),
            default_monitor: "default".to_string(),
            global_hotkeys_enabled: true,
            app_rules: Vec::new(),
            high_perf_gpu: false,
            allow_web_redirects: false,
            allow_web_pointer_input: false,
            close_to_tray: true,
            single_decode_clone: false,
            wallpapers_stopped: false,
            hide_desktop_icons_minutes: 0,
            hide_taskbar_when_idle: false,
            parallax_off: false,
            sound_reaction_off: false,
            start_with_windows: false,
            sync_windows_wallpaper: true,
            sync_windows_lockscreen: false,
            check_for_updates: true,
            onboarding_completed: false,
            workshop_notice_dismissed: false,
            widgets_tab_seen: false,
            playlist_interval_minutes: 0,
            playlist_favorites_only: false,
            playlist_shuffle: true,
            favorites: Vec::new(),
            hidden_wallpapers: Vec::new(),
            we_assets_override: None,
            extra_library_dirs: Vec::new(),
            imported_wallpapers: Vec::new(),
            monitors: BTreeMap::new(),
            display_ids: BTreeMap::new(),
            other_monitors: None,
            wallpaper_properties: BTreeMap::new(),
            wallpaper_audio: BTreeMap::new(),
            wallpaper_display: BTreeMap::new(),
            playlists: Vec::new(),
            library_folders: Vec::new(),
            shortcuts: Vec::new(),
            youtube_proxy: String::new(),
            steam_profile: String::new(),
            default_alignment: default_alignment(),
            playlist_change_on_start: false,
            hide_foldered_in_all: false,
            hide_we_presets: false,
            active_playlist_id: None,
            monitor_playlists: BTreeMap::new(),
            oled_care: OledCare::default(),
            day_playlists: DayPlaylists::default(),
            music: MusicWallpaperConfig::default(),
        }
    }
}

impl AppSettings {
    /// Whether wallpapers keep a cache: without freeing their memory there is nothing to reload.
    #[must_use]
    pub const fn uses_wallpaper_cache(&self) -> bool {
        self.wallpaper_cache && self.pause_free_memory
    }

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

    /// Like [`Self::load_or_default`], but a file whose contents cannot be parsed (damaged or
    /// empty) is renamed to `<name>.bad` (`.bad.1`, ... if taken) and the defaults are
    /// returned together with that backup path.
    ///
    /// A file that cannot be read, or cannot be moved aside, is left untouched and is an
    /// error.
    pub fn load_or_recover(path: &Path) -> Result<(Self, Option<PathBuf>), String> {
        if !path.is_file() {
            return Ok((Self::default(), None));
        }
        let raw = fs::read(path)
            .map_err(|e| format!("failed to read settings `{}`: {e}", path.display()))?;
        // Some editors prepend a UTF-8 byte order mark.
        let json = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
        match serde_json::from_slice::<Self>(json) {
            Ok(mut parsed) => {
                parsed.sanitize();
                Ok((parsed, None))
            }
            Err(err) => {
                let backup = unused_backup_path(path);
                fs::rename(path, &backup).map_err(|e| {
                    format!(
                        "failed to parse settings `{}` ({err}) and to move it aside: {e}",
                        path.display()
                    )
                })?;
                Ok((Self::default(), Some(backup)))
            }
        }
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
        // Replaces the old file in one step, so that a crash cannot lose the settings.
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

    /// Assigns `wallpaper_path` to `monitor_key` without changing what any other monitor shows.
    ///
    /// `"default"` replaces every assignment. A single monitor first turns the all-displays
    /// assignment into one entry per `connected` monitor, property overrides included, and
    /// keeps it in [`Self::other_monitors`] for monitors that are not connected now. Nothing
    /// changes if all displays already show `wallpaper_path`.
    pub fn assign_wallpaper(
        &mut self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        connected: &BTreeSet<String>,
    ) {
        if monitor_key == "default" {
            self.monitors.clear();
            self.other_monitors = None;
        } else if let Some(all) = self.monitors.get("default") {
            if all.wallpaper_path == wallpaper_path {
                return;
            }
            let all = all.clone();
            self.monitors.remove("default");
            for monitor in connected {
                self.monitors.insert(monitor.clone(), all.clone());
            }
            self.other_monitors = Some(all);
        }
        self.set_monitor_wallpaper(monitor_key, wallpaper_path);
    }

    /// The wallpapers to run with the `connected` monitors: every saved assignment whose file
    /// exists, plus [`Self::other_monitors`] on connected monitors without one. A `"default"`
    /// assignment covers all monitors, so nothing is added to it.
    #[must_use]
    pub fn worker_assignments(&self, connected: &BTreeSet<String>) -> BTreeMap<String, PathBuf> {
        let others = self
            .other_monitors
            .as_ref()
            .filter(|_| !self.monitors.contains_key("default"));
        others
            .into_iter()
            .flat_map(|a| connected.iter().map(move |m| (m, a)))
            .filter(|(m, _)| !self.monitors.contains_key(*m))
            .chain(&self.monitors)
            .filter(|(_, a)| a.wallpaper_path.exists())
            .map(|(k, a)| (k.clone(), a.wallpaper_path.clone()))
            .collect()
    }

    /// Resolves the assignment for `monitor_device`, falling back to `"default"` and then to
    /// [`Self::other_monitors`].
    #[must_use]
    pub fn assignment_for_monitor(
        &self,
        monitor_device: &str,
    ) -> Option<&MonitorWallpaperAssignment> {
        self.monitors
            .get(monitor_device)
            .or_else(|| self.monitors.get("default"))
            .or(self.other_monitors.as_ref())
    }

    /// Returns merged user property overrides for `wallpaper_path` (checking both
    /// `wallpaper_properties` and any matching monitor assignment).
    #[must_use]
    pub fn property_overrides_for_path(&self, wallpaper_path: &Path) -> BTreeMap<String, Value> {
        let key = normalize_wallpaper_key(wallpaper_path);
        let mut merged = BTreeMap::new();
        for assignment in self.other_monitors.iter().chain(self.monitors.values()) {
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
        for assignment in self
            .monitors
            .values_mut()
            .chain(self.other_monitors.as_mut())
        {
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
        let ov = WallpaperAudioOverride {
            muted,
            volume: volume.map(|v| v.min(100)),
            music_path: self.audio_override_for_path(wallpaper_path).music_path,
        };
        self.store_audio_override(wallpaper_path, ov);
    }

    /// Sets or removes the music played with `wallpaper_path`.
    pub fn set_wallpaper_music(&mut self, wallpaper_path: &Path, music_path: Option<PathBuf>) {
        let mut ov = self.audio_override_for_path(wallpaper_path);
        ov.music_path = music_path;
        self.store_audio_override(wallpaper_path, ov);
    }

    fn store_audio_override(&mut self, wallpaper_path: &Path, ov: WallpaperAudioOverride) {
        let key = normalize_wallpaper_key(wallpaper_path);
        if ov == WallpaperAudioOverride::default() {
            self.wallpaper_audio.remove(&key);
        } else {
            self.wallpaper_audio.insert(key, ov);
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

    /// Whether a wallpaper that runs with `before` can go on with these settings: the master
    /// volume and mute and the rules for pausing and silence reach it while it runs, and the
    /// others named here are for the app alone. A setting that is not named starts it again.
    #[must_use]
    pub fn same_for_running_wallpapers(&self, before: &Self) -> bool {
        let before = Self {
            master_volume: self.master_volume,
            muted: self.muted,
            pause_on_fullscreen: self.pause_on_fullscreen,
            pause_on_maximized: self.pause_on_maximized,
            pause_on_focus: self.pause_on_focus,
            pause_all_displays: self.pause_all_displays,
            pause_on_battery_saver: self.pause_on_battery_saver,
            pause_on_energy_saver: self.pause_on_energy_saver,
            pause_on_battery: self.pause_on_battery,
            mute_on_other_audio: self.mute_on_other_audio,
            mute_on_fullscreen: self.mute_on_fullscreen,
            mute_on_maximized: self.mute_on_maximized,
            resume_audio_minutes: self.resume_audio_minutes,
            app_rules: self.app_rules.clone(),
            smooth_transition: self.smooth_transition,
            global_hotkeys_enabled: self.global_hotkeys_enabled,
            close_to_tray: self.close_to_tray,
            hide_desktop_icons_minutes: self.hide_desktop_icons_minutes,
            hide_taskbar_when_idle: self.hide_taskbar_when_idle,
            start_with_windows: self.start_with_windows,
            sync_windows_wallpaper: self.sync_windows_wallpaper,
            sync_windows_lockscreen: self.sync_windows_lockscreen,
            check_for_updates: self.check_for_updates,
            playlist_interval_minutes: self.playlist_interval_minutes,
            playlist_favorites_only: self.playlist_favorites_only,
            playlist_shuffle: self.playlist_shuffle,
            extra_library_dirs: self.extra_library_dirs.clone(),
            steam_profile: self.steam_profile.clone(),
            ..before.clone()
        };
        *self == before
    }

    /// Returns the saved per-wallpaper alignment & playback speed override (default
    /// [`Self::default_alignment`] for pictures and videos, else `cover`, and `1.0`).
    #[must_use]
    pub fn display_override_for_path(&self, wallpaper_path: &Path) -> WallpaperDisplayOverride {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.wallpaper_display
            .get(&key)
            .cloned()
            .unwrap_or_else(|| WallpaperDisplayOverride {
                alignment: self.alignment_without_own(wallpaper_path),
                ..WallpaperDisplayOverride::default()
            })
    }

    fn alignment_without_own(&self, wallpaper: &Path) -> String {
        // The project is only read by those who have changed the setting.
        let chosen = self.default_alignment != default_alignment()
            && (crate::is_supported_media_wallpaper_file(wallpaper)
                || crate::WallpaperProject::load_or_infer_from_dir(wallpaper)
                    .is_some_and(|p| p.wallpaper_type() == crate::WallpaperType::Video));
        if chosen {
            self.default_alignment.clone()
        } else {
            default_alignment()
        }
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

    /// Whether any wallpaper is set to stop on its last picture, which is what the replay
    /// shortcut is for.
    #[must_use]
    pub fn has_play_limits(&self) -> bool {
        self.wallpaper_display
            .values()
            .any(|display| display.stop_after.is_some())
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

    /// Returns `true` if `wallpaper_path` is hidden from the library by the user.
    #[must_use]
    pub fn is_hidden(&self, wallpaper_path: &Path) -> bool {
        let key = normalize_wallpaper_key(wallpaper_path);
        self.hidden_wallpapers.iter().any(|k| k == &key)
    }

    /// Hides `wallpaper_path` from the library view (deduplicated). Returns `true` if newly hidden.
    pub fn hide_wallpaper(&mut self, wallpaper_path: &Path) -> bool {
        let key = normalize_wallpaper_key(wallpaper_path);
        if key.is_empty() || self.hidden_wallpapers.iter().any(|k| k == &key) {
            return false;
        }
        self.hidden_wallpapers.push(key);
        true
    }

    /// Unhides `wallpaper_path` if present in `hidden_wallpapers`.
    pub fn unhide_wallpaper(&mut self, wallpaper_path: &Path) -> bool {
        let key = normalize_wallpaper_key(wallpaper_path);
        let before = self.hidden_wallpapers.len();
        self.hidden_wallpapers.retain(|k| k != &key);
        self.hidden_wallpapers.len() != before
    }

    /// Restores all user-hidden wallpapers and returns how many were restored.
    pub fn clear_hidden_wallpapers(&mut self) -> usize {
        let count = self.hidden_wallpapers.len();
        self.hidden_wallpapers.clear();
        count
    }

    /// The playlist or library folder with this id: either can be rotated through.
    #[must_use]
    pub fn wallpaper_list(&self, id: &str) -> Option<&NamedPlaylist> {
        self.playlists
            .iter()
            .chain(&self.library_folders)
            .find(|list| list.id == id)
    }

    /// Sets or clears a per-display playlist and interval override (#78).
    pub fn set_monitor_playlist(
        &mut self,
        monitor_key: impl Into<String>,
        mut config: MonitorPlaylistConfig,
    ) {
        let key = monitor_key.into();
        let key = key.trim().to_string();
        if key.is_empty() {
            return;
        }
        config.playlist_id = config
            .playlist_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if let Some(ref pid) = config.playlist_id
            && pid != MONITOR_PLAYLIST_OFF
            && pid != MONITOR_PLAYLIST_ALL
            && self.wallpaper_list(pid).is_none()
        {
            config.playlist_id = None;
        }
        config.interval_minutes = config.interval_minutes.map(|m| m.min(1440));
        if config.is_inherit_all() {
            self.monitor_playlists.remove(&key);
        } else {
            self.monitor_playlists.insert(key, config);
        }
    }

    /// Adds a standalone external wallpaper file or folder to `imported_wallpapers` (deduplicated).
    pub fn add_imported_wallpaper(&mut self, path: PathBuf) -> bool {
        self.unhide_wallpaper(&path);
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
        self.default_alignment = normalize_alignment(&self.default_alignment);
        let language = self.language.trim().to_ascii_lowercase();
        self.language = match language.as_str() {
            "auto" => "auto".to_string(),
            "zh-cn" | "zh_cn" | "zh" | "zh-hans" => "zh-CN".to_string(),
            "zh-tw" | "zh_tw" | "zh-hant" | "zh_hant" | "zh-hk" | "zh-mo" => "zh-TW".to_string(),
            "tr" | "tr-tr" | "tr_tr" => "tr".to_string(),
            value if value.split(['-', '_']).next() == Some("es") => "es".to_string(),
            value if value.split(['-', '_']).next() == Some("pt") => "pt-BR".to_string(),
            value if value.split(['-', '_']).next() == Some("vi") => "vi".to_string(),
            "ar" | "ar-sa" | "ar_sa" | "ar-eg" => "ar".to_string(),
            value if value.split(['-', '_']).next() == Some("fa") => "fa".to_string(),
            value if value.split(['-', '_']).next() == Some("fr") => "fr".to_string(),
            "ru" | "ru-ru" | "ru_ru" => "ru".to_string(),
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
        sanitize_lists(&mut self.playlists);
        sanitize_lists(&mut self.library_folders);
        let mut seen_keys = std::collections::HashSet::new();
        let lists = [&self.playlists, &self.library_folders];
        self.shortcuts.retain(|shortcut| {
            // Two ways of writing the same keys count as one.
            parse_shortcut(&shortcut.keys)
                .is_some_and(|k| seen_keys.insert((k.ctrl, k.alt, k.shift, k.key)))
                && shortcut.playlist_id.as_deref().is_none_or(|id| {
                    matches!(id, MONITOR_PLAYLIST_ALL | SHORTCUT_PAUSE | SHORTCUT_MUTE)
                        || lists.iter().any(|l| l.iter().any(|p| p.id == id))
                })
        });
        self.shortcuts.truncate(MAX_SHORTCUTS);
        if let Some(ref active_id) = self.active_playlist_id
            && self.wallpaper_list(active_id).is_none()
        {
            self.active_playlist_id = None;
        }
        let mut seen_hidden = std::collections::HashSet::new();
        let mut clean_hidden = Vec::with_capacity(self.hidden_wallpapers.len());
        for raw in self.hidden_wallpapers.drain(..) {
            let norm = normalize_playlist_item(&raw);
            if !norm.is_empty() && seen_hidden.insert(norm.clone()) {
                clean_hidden.push(norm);
            }
        }
        self.hidden_wallpapers = clean_hidden;
        let valid_playlist_ids: std::collections::HashSet<String> =
            self.playlists.iter().map(|p| p.id.clone()).collect();
        self.monitor_playlists.retain(|mon, cfg| {
            if mon.trim().is_empty() {
                return false;
            }
            cfg.playlist_id = cfg
                .playlist_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .filter(|s| {
                    *s == MONITOR_PLAYLIST_OFF
                        || *s == MONITOR_PLAYLIST_ALL
                        || valid_playlist_ids.contains(*s)
                })
                .map(ToString::to_string);
            cfg.interval_minutes = cfg.interval_minutes.map(|m| m.min(1440));
            !cfg.is_inherit_all()
        });
        self.oled_care.max_minutes = self.oled_care.max_minutes.clamp(5, 1440);
        let mut times = std::mem::take(&mut self.day_playlists.times);
        times.retain(|t| {
            t.minute < 1440
                && (matches!(
                    t.playlist_id.as_str(),
                    MONITOR_PLAYLIST_ALL | PLAYLIST_FAVORITES
                ) || self.wallpaper_list(&t.playlist_id).is_some())
        });
        times.sort_by_key(|t| t.minute);
        times.dedup_by_key(|t| t.minute);
        times.truncate(48);
        self.day_playlists.times = times;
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

/// First of `<path>.bad`, `<path>.bad.1`, ... that nothing exists at.
fn unused_backup_path(path: &Path) -> PathBuf {
    let mut base = path.as_os_str().to_os_string();
    base.push(".bad");
    let mut candidate = PathBuf::from(&base);
    let mut n = 0u32;
    while candidate.symlink_metadata().is_ok() {
        n += 1;
        let mut numbered = base.clone();
        numbered.push(format!(".{n}"));
        candidate = PathBuf::from(numbered);
    }
    candidate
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
    // Linux program names have no suffix. A `.exe` from an older rule or a Wine program is
    // dropped; matching ignores it there.
    #[cfg(target_os = "linux")]
    return base.strip_suffix(".exe").unwrap_or(&base).to_string();
    #[cfg(not(target_os = "linux"))]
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

/// Trims named lists of wallpapers and drops unnamed ones and repeated entries.
fn sanitize_lists(lists: &mut Vec<NamedPlaylist>) {
    lists.retain(|list| !list.id.trim().is_empty() && !list.name.trim().is_empty());
    for list in lists {
        list.id = list.id.trim().to_string();
        list.name = list.name.trim().to_string();
        let mut seen = std::collections::HashSet::new();
        list.items.retain(|k| {
            let norm = normalize_playlist_item(k);
            !norm.is_empty() && seen.insert(norm)
        });
        for k in &mut list.items {
            *k = normalize_playlist_item(k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_folders_are_cleaned_and_persist() {
        let mut settings: AppSettings = serde_json::from_value(serde_json::json!({
            "library_folders": [
                { "id": " f1 ", "name": " Anime ", "items": ["c:/walls/a", "c:/walls/a", ""] },
                { "id": "f2", "name": "  " },
            ],
        }))
        .unwrap();
        settings.sanitize();
        assert_eq!(settings.library_folders.len(), 1);
        let folder = &settings.library_folders[0];
        assert_eq!((folder.id.as_str(), folder.name.as_str()), ("f1", "Anime"));
        assert_eq!(folder.items.len(), 1, "{:?}", folder.items);
        let saved = serde_json::to_value(&settings).unwrap();
        assert_eq!(saved["library_folders"][0]["name"], "Anime");
    }

    #[test]
    fn web_pointer_input_is_opt_in_and_persists() {
        let default = serde_json::to_value(AppSettings::default()).unwrap();
        assert!(default.get("allow_web_pointer_input").is_none());
        let config: AppSettings = serde_json::from_value(serde_json::json!({
            "allow_web_pointer_input": true,
        }))
        .unwrap();
        assert_eq!(
            serde_json::to_value(config).unwrap()["allow_web_pointer_input"],
            true
        );
    }

    #[test]
    fn web_redirect_setting_is_off_by_default_and_round_trips() {
        let mut cfg = AppSettings::default();
        let off = serde_json::to_string(&cfg).expect("serialize");
        assert!(!off.contains("allow_web_redirects"));
        let loaded: AppSettings = serde_json::from_str(&off).expect("missing value");
        assert!(!loaded.allow_web_redirects);
        cfg.allow_web_redirects = true;
        let on = serde_json::to_string(&cfg).expect("serialize");
        let loaded: AppSettings = serde_json::from_str(&on).expect("deserialize");
        assert_eq!(loaded, cfg);
    }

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

    /// Another process never finds the settings missing while they are being replaced.
    #[cfg(unix)]
    #[test]
    fn saving_never_leaves_a_moment_without_a_settings_file() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = std::env::temp_dir().join(format!("frame_rust_save_{}", std::process::id()));
        let path = dir.join("settings.json");
        let cfg = AppSettings::default();
        cfg.save(&path).expect("first save");
        let done = AtomicBool::new(false);
        let missing = std::thread::scope(|scope| {
            let watcher = scope.spawn(|| {
                let mut missing = false;
                while !done.load(Ordering::Relaxed) {
                    missing |= !path.exists();
                }
                missing
            });
            let saved: Result<(), String> = (0..500).try_for_each(|_| cfg.save(&path));
            done.store(true, Ordering::Relaxed);
            saved.expect("save again");
            watcher.join().unwrap()
        });
        let _ = fs::remove_dir_all(&dir);
        assert!(!missing);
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
        cfg.music.background_wallpaper_path = Some("My wallpapers/Waves".into());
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
    fn a_running_wallpaper_goes_on_unless_it_needs_the_change() {
        let before = AppSettings::default();
        let after = AppSettings {
            master_volume: 10,
            muted: true,
            pause_on_fullscreen: !before.pause_on_fullscreen,
            pause_on_maximized: !before.pause_on_maximized,
            pause_on_focus: !before.pause_on_focus,
            pause_all_displays: !before.pause_all_displays,
            pause_on_battery_saver: !before.pause_on_battery_saver,
            pause_on_energy_saver: !before.pause_on_energy_saver,
            pause_on_battery: !before.pause_on_battery,
            mute_on_other_audio: !before.mute_on_other_audio,
            mute_on_fullscreen: !before.mute_on_fullscreen,
            mute_on_maximized: !before.mute_on_maximized,
            resume_audio_minutes: 5,
            app_rules: vec![AppRule {
                exe_name: "obs64.exe".into(),
                action: AppRuleAction::KeepRunning,
            }],
            smooth_transition: !before.smooth_transition,
            global_hotkeys_enabled: !before.global_hotkeys_enabled,
            close_to_tray: !before.close_to_tray,
            hide_desktop_icons_minutes: 5,
            hide_taskbar_when_idle: !before.hide_taskbar_when_idle,
            start_with_windows: !before.start_with_windows,
            sync_windows_wallpaper: !before.sync_windows_wallpaper,
            sync_windows_lockscreen: !before.sync_windows_lockscreen,
            check_for_updates: !before.check_for_updates,
            playlist_interval_minutes: 30,
            playlist_favorites_only: !before.playlist_favorites_only,
            playlist_shuffle: !before.playlist_shuffle,
            extra_library_dirs: vec![PathBuf::from("wallpapers")],
            steam_profile: "https://steamcommunity.com/id/someone".into(),
            ..before.clone()
        };
        assert!(after.same_for_running_wallpapers(&before));

        // Workers read these when they start.
        let needed: [fn(&mut AppSettings); 5] = [
            |s| s.target_fps += 1,
            |s| s.pause_free_memory = !s.pause_free_memory,
            |s| s.high_perf_gpu = !s.high_perf_gpu,
            |s| s.language = "tr".into(),
            |s| s.we_assets_override = Some(PathBuf::from("assets")),
        ];
        for (i, change) in needed.into_iter().enumerate() {
            let mut after = after.clone();
            change(&mut after);
            assert!(!after.same_for_running_wallpapers(&before), "change {i}");
        }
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
        // Added music survives a volume change, and an entry with only music is kept.
        cfg.set_wallpaper_music(wp, Some(PathBuf::from("song.mp3")));
        cfg.set_audio_override_for_path(wp, false, Some(40));
        cfg.set_audio_override_for_path(wp, false, None);
        assert_eq!(
            cfg.audio_override_for_path(wp).music_path,
            Some(PathBuf::from("song.mp3"))
        );
        cfg.set_wallpaper_music(wp, None);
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
        #[cfg(not(target_os = "linux"))]
        assert_eq!(cfg.app_rules[0].exe_name, "chrome.exe");
        #[cfg(target_os = "linux")]
        assert_eq!(cfg.app_rules[0].exe_name, "chrome");
        assert_eq!(cfg.app_rules[0].action, AppRuleAction::KeepRunning);
        #[cfg(not(target_os = "linux"))]
        assert_eq!(cfg.app_rules[1].exe_name, "vlc.exe");
        #[cfg(target_os = "linux")]
        assert_eq!(cfg.app_rules[1].exe_name, "vlc");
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

        let mut tw_cfg = AppSettings {
            language: "zh-tw".to_string(),
            ..AppSettings::default()
        };
        tw_cfg.sanitize();
        assert_eq!(tw_cfg.language, "zh-TW");
        let tw_roundtrip: AppSettings =
            serde_json::from_str(&tw_cfg.to_pretty_json().unwrap()).unwrap();
        assert_eq!(tw_roundtrip.language, "zh-TW");

        let mut tr_cfg = AppSettings {
            language: "tr-TR".to_string(),
            ..AppSettings::default()
        };
        tr_cfg.sanitize();
        assert_eq!(tr_cfg.language, "tr");
        let tr_roundtrip: AppSettings =
            serde_json::from_str(&tr_cfg.to_pretty_json().unwrap()).unwrap();
        assert_eq!(tr_roundtrip.language, "tr");

        for language in ["ru", "ru-RU", "ru_RU"] {
            let mut russian = AppSettings {
                language: language.to_string(),
                ..AppSettings::default()
            };
            russian.sanitize();
            assert_eq!(russian.language, "ru");
        }

        for language in ["fr", "fr-FR", "fr_CH", "fr-CA"] {
            let mut french = AppSettings {
                language: language.to_string(),
                ..AppSettings::default()
            };
            french.sanitize();
            assert_eq!(french.language, "fr");
            let roundtrip: AppSettings =
                serde_json::from_str(&french.to_pretty_json().unwrap()).unwrap();
            assert_eq!(roundtrip.language, "fr");
        }

        for language in ["es", "es-ES", "es_CO", "es-MX"] {
            let mut spanish = AppSettings {
                language: language.to_string(),
                ..AppSettings::default()
            };
            spanish.sanitize();
            assert_eq!(spanish.language, "es");
            let roundtrip: AppSettings =
                serde_json::from_str(&spanish.to_pretty_json().unwrap()).unwrap();
            assert_eq!(roundtrip.language, "es");
        }

        for language in ["pt", "pt-BR", "pt_BR", "pt-PT"] {
            let mut portuguese = AppSettings {
                language: language.to_string(),
                ..AppSettings::default()
            };
            portuguese.sanitize();
            assert_eq!(portuguese.language, "pt-BR");
            let roundtrip: AppSettings =
                serde_json::from_str(&portuguese.to_pretty_json().unwrap()).unwrap();
            assert_eq!(roundtrip.language, "pt-BR");
        }

        for language in ["fa", "fa-IR", "fa_IR"] {
            let mut persian = AppSettings {
                language: language.to_string(),
                ..AppSettings::default()
            };
            persian.sanitize();
            assert_eq!(persian.language, "fa");
            let roundtrip: AppSettings =
                serde_json::from_str(&persian.to_pretty_json().unwrap()).unwrap();
            assert_eq!(roundtrip.language, "fa");
        }

        let mut invalid = AppSettings {
            language: "français".to_string(),
            ..AppSettings::default()
        };
        invalid.sanitize();
        assert_eq!(invalid.language, "en");
    }

    #[test]
    fn damaged_settings_are_kept_aside_and_never_overwrite_a_backup() {
        let dir = std::env::temp_dir().join(format!("frame-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let load = || AppSettings::load_or_recover(&path).unwrap();
        assert_eq!(load().1, None);
        for (body, name) in [
            (&b"garbage{{"[..], "settings.json.bad"),
            (b"", "settings.json.bad.1"),
            (b"\xff\xfe\x00", "settings.json.bad.2"),
        ] {
            fs::write(&path, body).unwrap();
            let (loaded, backup) = load();
            assert_eq!(loaded.language, AppSettings::default().language);
            assert_eq!(backup, Some(dir.join(name)));
            assert_eq!(fs::read(dir.join(name)).unwrap(), body);
            assert!(!path.exists());
        }
        fs::write(&path, "\u{feff}{\"language\": \"tr\"}").unwrap();
        let (loaded, backup) = load();
        assert_eq!((loaded.language.as_str(), backup), ("tr", None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_settings_are_not_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("frame-unreadable-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads any file, so there is nothing to check then.
        if fs::read(&path).is_err() {
            assert!(AppSettings::load_or_recover(&path).is_err());
            assert!(path.exists() && !dir.join("settings.json.bad").exists());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    fn connected(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    fn shown(cfg: &AppSettings, monitor: &str) -> Option<PathBuf> {
        cfg.assignment_for_monitor(monitor)
            .map(|a| a.wallpaper_path.clone())
    }

    fn all_displays(path: &str) -> AppSettings {
        let mut cfg = AppSettings::default();
        cfg.set_monitor_wallpaper("default", PathBuf::from(path));
        cfg.monitors
            .get_mut("default")
            .expect("default")
            .property_overrides
            .insert("speed".into(), Value::from(2));
        cfg
    }

    #[test]
    fn assigning_one_display_leaves_the_others_their_wallpaper_and_properties() {
        let mut cfg = all_displays("/a");
        cfg.assign_wallpaper("D2", "/b".into(), &connected(&["D1", "D2", "D3"]));
        assert_eq!(shown(&cfg, "D2"), Some("/b".into()));
        for other in ["D1", "D3"] {
            let kept = cfg.assignment_for_monitor(other).expect(other);
            assert_eq!(kept.wallpaper_path, PathBuf::from("/a"));
            assert_eq!(kept.property_overrides["speed"], Value::from(2));
            assert!(cfg.monitors.contains_key(other));
        }
        assert!(cfg.monitors["D2"].property_overrides.is_empty());
        assert!(!cfg.monitors.contains_key("default"));
    }

    #[test]
    fn a_monitor_plugged_in_after_the_split_shows_the_all_displays_wallpaper() {
        let mut cfg = all_displays("/a");
        cfg.assign_wallpaper("D1", "/b".into(), &connected(&["D1", "D2"]));
        assert_eq!(shown(&cfg, "D9"), Some("/a".into()));
        // Also after a restart.
        let saved = cfg.to_pretty_json().expect("serialize");
        let loaded: AppSettings = serde_json::from_str(&saved).expect("parse");
        assert_eq!(shown(&loaded, "D9"), Some("/a".into()));
    }

    #[test]
    fn assigning_all_displays_replaces_every_display() {
        let mut cfg = all_displays("/a");
        cfg.assign_wallpaper("D1", "/b".into(), &connected(&["D1", "D2"]));
        cfg.assign_wallpaper("default", "/c".into(), &connected(&["D1", "D2"]));
        assert_eq!(cfg.monitors.len(), 1);
        assert_eq!(cfg.other_monitors, None);
        assert_eq!(shown(&cfg, "D9"), Some("/c".into()));
    }

    #[test]
    fn giving_one_display_the_wallpaper_all_already_show_does_not_split() {
        let mut cfg = all_displays("/a");
        let before = cfg.clone();
        cfg.assign_wallpaper("D1", "/a".into(), &connected(&["D1", "D2"]));
        assert_eq!(cfg, before);
    }

    #[test]
    fn settings_written_before_this_field_load_unchanged() {
        let old = r#"{"monitors":{"default":{"wallpaper_path":"/a"}}}"#;
        let cfg: AppSettings = serde_json::from_str(old).expect("parse");
        assert_eq!(cfg.other_monitors, None);
        assert_eq!(shown(&cfg, "D1"), Some("/a".into()));
        assert!(
            !cfg.to_pretty_json()
                .expect("json")
                .contains("other_monitors")
        );
    }

    #[test]
    fn worker_assignments_cover_connected_monitors_without_an_entry() {
        let dir = std::env::temp_dir().join(format!("frame-assign-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, "").expect("a");
        std::fs::write(&b, "").expect("b");
        let mut cfg = AppSettings::default();
        cfg.set_monitor_wallpaper("default", a.clone());
        let two = connected(&["D1", "D2"]);
        assert_eq!(
            cfg.worker_assignments(&two),
            BTreeMap::from([("default".to_string(), a.clone())])
        );
        cfg.assign_wallpaper("D2", b.clone(), &two);
        let replugged = cfg.worker_assignments(&connected(&["D2", "D3"]));
        assert_eq!(replugged.get("D2"), Some(&b));
        assert_eq!(replugged.get("D3"), Some(&a));
        std::fs::remove_dir_all(dir).expect("cleanup");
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
                background_path: Some("test.png".into()),
                background_wallpaper_path: None,
                background_blur: 255,
                background_brightness: 200,
                background_opacity: 120,
                show_album_art: true,
                show_track_info: false,
                show_progress: true,
                exclude_browsers: true,
                fetch_hd_covers: true,
                show_controls: false,
            },
            ..AppSettings::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.music.source_filter, "apple_music");
        assert!(!cfg.music.visualizer_enabled);
        assert_eq!(cfg.music.visualizer_style, "wave");
        assert_eq!(cfg.music.backdrop_style, "blur");
        assert_eq!(cfg.music.background_blur, 24);
        assert_eq!(cfg.music.background_brightness, 150);
        assert_eq!(cfg.music.background_opacity, 100);
    }

    #[test]
    fn music_config_keeps_a_wallpaper_background_exclusive() {
        let mut music = MusicWallpaperConfig {
            background_path: Some("cover.png".into()),
            background_wallpaper_path: Some("live-scene".into()),
            ..MusicWallpaperConfig::default()
        };
        music.sanitize();
        assert_eq!(music.background_path, None);
        assert_eq!(
            music.background_wallpaper_path.as_deref(),
            Some("live-scene")
        );
        music.background_wallpaper_path = Some("  ".into());
        music.background_path = Some("cover.png".into());
        music.sanitize();
        assert_eq!(music.background_wallpaper_path, None);
        assert_eq!(music.background_path.as_deref(), Some("cover.png"));
    }

    #[test]
    fn oled_care_counts_the_time_of_one_wallpaper_across_restarts() {
        let show = |display: &str, wallpaper: &str| (display.to_string(), wallpaper.to_string());
        let mut cfg = AppSettings::default();
        cfg.oled_care.max_minutes = 30;
        let showing = [show("D1", "a"), show("D2", "b")];
        assert!(cfg.oled_care.note_shown(&showing, 1000).is_empty());

        // A restart in between.
        let json = serde_json::to_string(&cfg).unwrap();
        let mut care = serde_json::from_str::<AppSettings>(&json)
            .unwrap()
            .oled_care;
        assert_eq!(care, cfg.oled_care);

        // D2 got another wallpaper, so its time starts again.
        let showing = [show("D1", "a"), show("D2", "c")];
        assert!(care.note_shown(&showing, 1000 + 1799).is_empty());
        assert_eq!(care.note_shown(&showing, 1000 + 1800), ["D1"]);
        // The only wallpaper of a playlist stays; it is not due again at once.
        assert!(care.note_shown(&showing, 1000 + 1801).is_empty());

        // A clock set back does not stop the count for good.
        assert!(care.note_shown(&showing, 10).is_empty());
        assert_eq!(care.note_shown(&showing, 10 + 1800), ["D1", "D2"]);
        // A display that is gone is forgotten.
        care.note_shown(&showing[..1], 2000);
        assert_eq!(care.shown.len(), 1);
    }

    #[test]
    fn hidden_wallpapers_and_monitor_playlists_roundtrip_and_sanitize() {
        let mut cfg = AppSettings::default();
        cfg.playlists.push(NamedPlaylist {
            id: "pl-chill".into(),
            name: "Chill".into(),
            items: vec!["c:/wallpapers/a".into()],
        });
        assert!(cfg.hide_wallpaper(Path::new(r"C:\Wallpapers\Extra.mp4")));
        // Linux paths keep their case and backslashes.
        let same = if cfg!(target_os = "linux") {
            r"C:\Wallpapers\Extra.mp4/"
        } else {
            "c:/wallpapers/extra.mp4"
        };
        assert!(!cfg.hide_wallpaper(Path::new(same)));
        assert!(cfg.is_hidden(Path::new(r"C:\Wallpapers\Extra.mp4")));

        cfg.set_monitor_playlist(
            r"\\.\DISPLAY1",
            MonitorPlaylistConfig {
                playlist_id: Some("pl-chill".into()),
                interval_minutes: Some(9999),
            },
        );
        cfg.set_monitor_playlist(
            r"\\.\DISPLAY2",
            MonitorPlaylistConfig {
                playlist_id: Some("deleted-playlist".into()),
                interval_minutes: None,
            },
        );
        cfg.sanitize();
        assert_eq!(
            cfg.monitor_playlists[r"\\.\DISPLAY1"].interval_minutes,
            Some(1440)
        );
        assert!(!cfg.monitor_playlists.contains_key(r"\\.\DISPLAY2"));

        let json = cfg.to_pretty_json().unwrap();
        let back: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.hidden_wallpapers.len(), 1);
        assert_eq!(
            back.monitor_playlists[r"\\.\DISPLAY1"]
                .playlist_id
                .as_deref(),
            Some("pl-chill")
        );

        assert_eq!(cfg.clear_hidden_wallpapers(), 1);
        assert!(!cfg.is_hidden(Path::new(r"C:\Wallpapers\Extra.mp4")));
    }

    #[test]
    fn a_shortcut_never_takes_the_keys_every_program_needs() {
        let keys = parse_shortcut("Ctrl+Down").unwrap();
        assert_eq!(
            (keys.ctrl, keys.alt, keys.shift, keys.key),
            (true, false, false, 0x28)
        );
        assert_eq!(parse_shortcut("Ctrl+Alt+K").unwrap().key, u32::from(b'K'));
        assert_eq!(parse_shortcut("Ctrl+Shift+7").unwrap().key, u32::from(b'7'));
        assert_eq!(parse_shortcut("Alt+F12").unwrap().key, 0x7B);
        assert_eq!(parse_shortcut("Ctrl+Num0").unwrap().key, 0x60);
        for refused in [
            "Down",
            "Shift+Left",
            "Ctrl+C",
            "Alt+F",
            "Alt+F4",
            "Ctrl+Alt+N",
            "Ctrl+Alt+Shift+R",
            "Ctrl+Ctrl+Up",
            "Ctrl+A+B",
            "Ctrl+Tab",
            "Ctrl+F25",
            "Ctrl+",
            "",
            "Ctrl+k",
        ] {
            assert_eq!(parse_shortcut(refused), None, "{refused}");
        }
    }

    #[test]
    fn playlists_follow_the_time_of_day() {
        let at = |minute, id: &str| PlaylistTime {
            minute,
            playlist_id: id.into(),
        };
        let mut settings = AppSettings::default();
        settings.day_playlists.enabled = true;
        settings.day_playlists.times = vec![
            at(1380, MONITOR_PLAYLIST_ALL),
            at(420, PLAYLIST_FAVORITES),
            at(600, "deleted"),
            at(1440, MONITOR_PLAYLIST_ALL),
        ];
        settings.sanitize();
        let day = &mut settings.day_playlists;
        assert_eq!(day.times.len(), 2);

        // At three in the night, the list of yesterday evening. Once: then the user may pick.
        assert_eq!(day.take_due(10, 180).as_deref(), Some(MONITOR_PLAYLIST_ALL));
        assert_eq!(day.take_due(10, 419), None);
        assert_eq!(day.take_due(10, 420).as_deref(), Some(PLAYLIST_FAVORITES));
        assert_eq!(day.take_due(10, 1379), None);
        // Asleep over the evening, and the whole next day.
        assert_eq!(day.take_due(11, 60).as_deref(), Some(MONITOR_PLAYLIST_ALL));
        assert_eq!(day.take_due(12, 500).as_deref(), Some(PLAYLIST_FAVORITES));
        // Another list for the time it is now counts at once, one for another time does not.
        day.times[1] = at(1300, PLAYLIST_FAVORITES);
        assert_eq!(day.take_due(12, 501), None);
        day.times[0] = at(420, MONITOR_PLAYLIST_ALL);
        assert_eq!(day.take_due(12, 502).as_deref(), Some(MONITOR_PLAYLIST_ALL));
        day.enabled = false;
        assert_eq!(day.take_due(13, 1301), None);
    }

    #[test]
    fn days_are_counted_over_months_and_leap_years() {
        for ((y, m, d), (y2, m2, d2)) in [
            ((2026, 12, 31), (2027, 1, 1)),
            ((2027, 2, 28), (2027, 3, 1)),
            ((2028, 2, 28), (2028, 2, 29)),
            ((2028, 2, 29), (2028, 3, 1)),
            ((2027, 4, 30), (2027, 5, 1)),
        ] {
            assert_eq!(
                day_number(y2, m2, d2) - day_number(y, m, d),
                1,
                "{y}-{m}-{d}"
            );
        }
        assert_eq!(day_number(2028, 1, 1) - day_number(2027, 1, 1), 365);
    }

    #[test]
    fn shortcuts_without_a_use_are_dropped() {
        let shortcut = |keys: &str, playlist: Option<&str>| Shortcut {
            keys: keys.into(),
            playlist_id: playlist.map(Into::into),
            monitor: None,
        };
        let mut settings = AppSettings {
            playlists: vec![NamedPlaylist {
                id: "a".into(),
                name: "A".into(),
                items: Vec::new(),
            }],
            // A folder is as good as a playlist.
            library_folders: vec![NamedPlaylist {
                id: "folder".into(),
                name: "F".into(),
                items: Vec::new(),
            }],
            active_playlist_id: Some("folder".into()),
            shortcuts: vec![
                shortcut("Ctrl+Down", Some("a")),
                shortcut("Ctrl+Down", None),
                shortcut("Ctrl+Up", Some("deleted")),
                shortcut("Ctrl+Left", Some(MONITOR_PLAYLIST_ALL)),
                shortcut("Ctrl+C", None),
                shortcut("Ctrl+Right", None),
                shortcut("Ctrl+F8", Some("folder")),
                shortcut("Ctrl+F9", Some(SHORTCUT_PAUSE)),
                shortcut("Ctrl+F10", Some(SHORTCUT_MUTE)),
            ],
            ..AppSettings::default()
        };
        settings.sanitize();
        assert_eq!(settings.active_playlist_id.as_deref(), Some("folder"));
        let kept: Vec<&str> = settings.shortcuts.iter().map(|s| s.keys.as_str()).collect();
        assert_eq!(
            kept,
            [
                "Ctrl+Down",
                "Ctrl+Left",
                "Ctrl+Right",
                "Ctrl+F8",
                "Ctrl+F9",
                "Ctrl+F10"
            ]
        );
    }

    #[test]
    fn pictures_and_videos_take_the_chosen_alignment_unless_they_have_their_own() {
        let dir = std::env::temp_dir().join(format!("frame-align-{}", std::process::id()));
        for (name, project) in [
            ("film", r#"{"type":"video","file":"a.mp4"}"#),
            ("scene", r#"{"type":"scene","file":"scene.json"}"#),
        ] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("project.json"), project).unwrap();
        }
        let picture = dir.join("p.jpg");
        std::fs::write(&picture, "").unwrap();
        let mut s = AppSettings::default();
        let of = |s: &AppSettings, path: &Path| s.display_override_for_path(path).alignment;
        assert_eq!(of(&s, &picture), "cover");
        s.default_alignment = "contain".into();
        assert_eq!(of(&s, &picture), "contain");
        assert_eq!(of(&s, &dir.join("film")), "contain");
        assert_eq!(of(&s, &dir.join("scene")), "cover");
        s.set_display_override_for_path(&picture, "stretch", 1.0);
        assert_eq!(of(&s, &picture), "stretch");
        s.default_alignment = "nonsense".into();
        s.sanitize();
        assert_eq!(s.default_alignment, "cover");
        let _ = std::fs::remove_dir_all(dir);
    }
}
