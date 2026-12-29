//! Synchronizes the static Windows desktop wallpaper and lock screen image to a still
//! frame of the currently active live wallpaper (issue #57), with automatic backup and
//! restoration of the user's original Windows wallpaper / lock screen when disabled.
//!
//! - **Desktop wallpaper**: Per-monitor via COM `IDesktopWallpaper::SetWallpaper` (matched
//!   by monitor `RECT`), with automatic fallback to `SystemParametersInfoW(SPI_SETDESKWALLPAPER)`.
//! - **Lock screen**: WinRT `Windows.System.UserProfile.LockScreen::SetImageFileAsync` on a
//!   dedicated MTA thread (`COINIT_MULTITHREADED`) so async WinRT calls never block STA.
//! - **Still generation**:
//!   - `Image`: copies `.png`/`.jpg`/`.bmp` directly, or transcodes `.webp`/`.gif` frame 0 to `.png`.
//!   - `Video`: native full-resolution frame via `frame-tools video-thumb --max-width 0`,
//!     falling back to Windows Media Foundation (`IMFSourceReader`) or `project.json` preview.
//!   - `Scene` / `Preset`: off-screen render via `frame-tools render-scene --skip-text --use-saved-props`
//!     so clocks/dates never freeze at capture time, falling back to `project.json` preview.
//!   - `Live2D`: off-screen render via `frame-tools render-live2d`, falling back to preview.
//!   - `Web` / `Application` / `Other`: uses `project.json` preview image.

mod virtual_desktops;

use std::collections::BTreeMap;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use frame_desktop_host::enumerate_monitors;
use frame_scene::{AppSettings, WallpaperProject, WallpaperType};
use serde::{Deserialize, Serialize};
use windows::Foundation::{AsyncStatus, IAsyncAction, IAsyncOperation};
use windows::Storage::StorageFile;
use windows::Storage::Streams::DataReader;
use windows::System::UserProfile::LockScreen;
use windows::Win32::Foundation::RECT;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    DESKTOP_WALLPAPER_POSITION, DWPOS_FILL, DWPOS_SPAN, DesktopWallpaper, IDesktopWallpaper,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETDESKWALLPAPER, SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE,
    SystemParametersInfoW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SCENE_CAPTURE_TIMEOUT: Duration = Duration::from_secs(25);
const VIDEO_CAPTURE_TIMEOUT: Duration = Duration::from_secs(12);
const LIVE2D_CAPTURE_TIMEOUT: Duration = Duration::from_secs(15);
const WINRT_ASYNC_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LOCKSCREEN_BACKUP_BYTES: u64 = 32 * 1024 * 1024;

/// Persistent backup of the user's original Windows static wallpaper and lock screen image.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct StaticWallpaperBackup {
    /// Whether the original static desktop wallpaper has been captured before modification.
    pub desktop_saved: bool,
    /// A Task View update may need restoring, including after a partial failure.
    pub task_view_saved: bool,
    /// Original `DESKTOP_WALLPAPER_POSITION` enum discriminant.
    pub desktop_position: Option<i32>,
    /// Global fallback path from `SPI_GETDESKWALLPAPER`.
    pub desktop_global_path: Option<PathBuf>,
    /// Per-monitor original wallpaper paths keyed by `IDesktopWallpaper` device ID.
    pub desktop_monitors: BTreeMap<String, PathBuf>,
    /// Whether the original lock screen image has been captured before modification.
    pub lockscreen_saved: bool,
    /// Saved copy of the original lock screen image bytes.
    pub lockscreen_backup_file: Option<PathBuf>,
}

impl StaticWallpaperBackup {
    /// Returns the default backup JSON path adjacent to `settings.json`.
    #[must_use]
    pub fn default_path() -> PathBuf {
        AppSettings::default_path()
            .parent()
            .map(|p| p.join("static_wallpaper_backup.json"))
            .unwrap_or_else(|| PathBuf::from("static_wallpaper_backup.json"))
    }

    /// Loads the backup file or returns [`Self::default`] if absent or unreadable.
    #[must_use]
    pub fn load_or_default(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Persists the backup file atomically (`write .tmp` -> `rename`).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create backup dir `{}`: {e}", parent.display()))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize static wallpaper backup: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)
            .map_err(|e| format!("failed to write temp backup `{}`: {e}", tmp.display()))?;
        fs::rename(&tmp, path)
            .map_err(|e| format!("failed to commit backup `{}`: {e}", path.display()))?;
        Ok(())
    }
}

/// Returns the cache directory for generated static still frames and backup copies.
#[must_use]
pub fn static_sync_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("frame-rust").join("static-sync")
}

/// Snapshot of the settings fields needed to generate and apply a static still frame.
#[derive(Debug, Clone)]
pub struct StaticSyncSettingsSnapshot {
    /// Apply still to the Windows desktop wallpaper.
    pub sync_desktop: bool,
    /// Apply still to the Windows lock screen.
    pub sync_lockscreen: bool,
    /// Multi-monitor layout mode (`"per_monitor"`, `"clone"`, or `"span"`).
    pub display_mode: String,
    /// Prefer discrete/high-performance GPU during off-screen scene renders.
    pub high_perf_gpu: bool,
    /// Optional manual Wallpaper Engine `assets/` override.
    pub we_assets_override: Option<PathBuf>,
}

impl StaticSyncSettingsSnapshot {
    /// Captures the relevant sync settings from `AppSettings`.
    #[must_use]
    pub fn from_settings(settings: &AppSettings) -> Self {
        Self {
            sync_desktop: settings.sync_windows_wallpaper,
            sync_lockscreen: settings.sync_windows_lockscreen,
            display_mode: settings.display_mode.clone(),
            high_perf_gpu: settings.high_perf_gpu,
            we_assets_override: settings.we_assets_override.clone(),
        }
    }
}

enum SyncJob {
    Apply {
        generation: u64,
        monitor_key: String,
        wallpaper_path: PathBuf,
        worker_exe: PathBuf,
        snapshot: StaticSyncSettingsSnapshot,
        update_lockscreen: bool,
    },
    RestoreDesktop,
    RestoreLockscreen,
}

/// Non-blocking background coordinator for static Windows desktop wallpaper & lock screen sync.
///
/// Serializes all COM (`IDesktopWallpaper`), WinRT (`LockScreen`), backup JSON, and off-screen
/// capture work onto a dedicated STA worker thread so `frame-ui` never blocks or races.
pub struct StaticWallpaperSyncer {
    tx: mpsc::Sender<SyncJob>,
    next_gen: Arc<AtomicU64>,
    latest_by_monitor: Arc<Mutex<BTreeMap<String, u64>>>,
}

impl StaticWallpaperSyncer {
    /// Spawns the background static wallpaper sync worker thread.
    #[must_use]
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<SyncJob>();
        let next_gen = Arc::new(AtomicU64::new(1));
        let latest_by_monitor = Arc::new(Mutex::new(BTreeMap::<String, u64>::new()));
        let latest_clone = Arc::clone(&latest_by_monitor);

        let _ = thread::Builder::new()
            .name("frame-static-wallpaper".to_string())
            .spawn(move || worker_loop(rx, latest_clone));

        Self {
            tx,
            next_gen,
            latest_by_monitor,
        }
    }

    /// Schedules asynchronous still capture and Windows desktop/lock-screen application.
    ///
    /// Does nothing if both `sync_windows_wallpaper` and `sync_windows_lockscreen` are `false`.
    pub fn schedule_apply(
        &self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        worker_exe: PathBuf,
        settings: &AppSettings,
        update_lockscreen: bool,
    ) {
        let snapshot = StaticSyncSettingsSnapshot::from_settings(settings);
        let wants_lockscreen = snapshot.sync_lockscreen && update_lockscreen;
        if !snapshot.sync_desktop && !wants_lockscreen {
            return;
        }
        let key = if monitor_key.trim().is_empty() {
            "default".to_string()
        } else {
            monitor_key.trim().to_string()
        };
        let gen_id = self.next_gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut map) = self.latest_by_monitor.lock() {
            if key == "default" {
                // Applying across all monitors supersedes any pending per-monitor jobs.
                map.clear();
            }
            map.insert(key.clone(), gen_id);
        }
        let _ = self.tx.send(SyncJob::Apply {
            generation: gen_id,
            monitor_key: key,
            wallpaper_path,
            worker_exe,
            snapshot,
            update_lockscreen: wants_lockscreen,
        });
    }

    /// Restores the user's backed-up original Windows desktop wallpaper asynchronously.
    pub fn schedule_restore_desktop(&self) {
        let _ = self.tx.send(SyncJob::RestoreDesktop);
    }

    /// Restores the user's backed-up original Windows lock screen image asynchronously.
    pub fn schedule_restore_lockscreen(&self) {
        let _ = self.tx.send(SyncJob::RestoreLockscreen);
    }
}

impl Default for StaticWallpaperSyncer {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII COM apartment guard ensuring `CoUninitialize` is paired with every successful init.
struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    fn init_sta() -> Self {
        // SAFETY: Standard Win32 STA COM initialization paired with `CoUninitialize` in `Drop`.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }

    fn init_mta() -> Self {
        // SAFETY: Standard Win32 MTA COM initialization paired with `CoUninitialize` in `Drop`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: Matches the successful `CoInitializeEx` call on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// RAII wrapper for COM task-memory strings (`PWSTR`) returned by `IDesktopWallpaper`.
struct CoTaskMemStr(PWSTR);

impl CoTaskMemStr {
    fn to_string_lossy(&self) -> String {
        if self.0.is_null() {
            return String::new();
        }
        // SAFETY: `IDesktopWallpaper` returns a valid NUL-terminated UTF-16 string owned until `CoTaskMemFree`.
        unsafe { self.0.to_string().unwrap_or_default() }
    }
}

impl Drop for CoTaskMemStr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Frees the COM-allocated `PWSTR` returned by `IDesktopWallpaper`.
            unsafe {
                CoTaskMemFree(Some(self.0.0.cast()));
            }
        }
    }
}

fn worker_loop(rx: mpsc::Receiver<SyncJob>, latest_by_monitor: Arc<Mutex<BTreeMap<String, u64>>>) {
    let _com = ComGuard::init_sta();
    let backup_path = StaticWallpaperBackup::default_path();
    let sync_dir = static_sync_dir();

    while let Ok(job) = rx.recv() {
        match job {
            SyncJob::Apply {
                generation,
                monitor_key,
                wallpaper_path,
                worker_exe,
                snapshot,
                update_lockscreen,
            } => {
                let is_latest = latest_by_monitor
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&monitor_key).copied())
                    .is_none_or(|cur| cur == generation);
                if !is_latest {
                    continue;
                }

                let (width, height) = resolve_target_dimensions(&monitor_key);
                let still_path = match capture_still_for_wallpaper(
                    &wallpaper_path,
                    &monitor_key,
                    generation,
                    width,
                    height,
                    &worker_exe,
                    &snapshot,
                    &sync_dir,
                ) {
                    Ok(Some(p)) => p,
                    Ok(None) => continue,
                    Err(err) => {
                        tracing::warn!(
                            "static wallpaper still capture skipped for `{}`: {err}",
                            wallpaper_path.display()
                        );
                        continue;
                    }
                };

                // Re-check supersession right after potentially slow off-screen render.
                let still_latest = latest_by_monitor
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&monitor_key).copied())
                    .is_none_or(|cur| cur == generation);
                if !still_latest {
                    continue;
                }

                if snapshot.sync_desktop
                    && let Err(err) = apply_desktop_wallpaper(
                        &monitor_key,
                        &still_path,
                        &snapshot.display_mode,
                        &backup_path,
                        &sync_dir,
                    )
                {
                    tracing::warn!("failed to sync static Windows desktop wallpaper: {err}");
                }

                if update_lockscreen
                    && let Err(err) =
                        apply_lockscreen_wallpaper(&still_path, &backup_path, &sync_dir)
                {
                    tracing::warn!("failed to sync Windows lock screen image: {err}");
                }
            }
            SyncJob::RestoreDesktop => {
                if let Err(err) = restore_desktop_wallpaper(&backup_path) {
                    tracing::warn!("failed to restore original Windows desktop wallpaper: {err}");
                }
            }
            SyncJob::RestoreLockscreen => {
                if let Err(err) = restore_lockscreen_wallpaper(&backup_path) {
                    tracing::warn!("failed to restore original Windows lock screen: {err}");
                }
            }
        }
    }
}

fn resolve_target_dimensions(monitor_key: &str) -> (u32, u32) {
    let monitors = enumerate_monitors().unwrap_or_default();
    let chosen = if monitor_key != "default" {
        monitors
            .iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(monitor_key))
            .or_else(|| monitors.iter().find(|m| m.is_primary))
            .or_else(|| monitors.first())
    } else {
        monitors
            .iter()
            .find(|m| m.is_primary)
            .or_else(|| monitors.first())
    };
    let (w, h) = chosen
        .map(|m| (m.bounds.width(), m.bounds.height()))
        .unwrap_or((1920, 1080));
    (w.clamp(640, 3840), h.clamp(360, 2160))
}

fn sanitize_monitor_slug(monitor_key: &str) -> String {
    let mut slug: String = monitor_key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    while slug.contains("__") {
        slug = slug.replace("__", "_");
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

fn cleanup_old_stills(dir: &Path, prefix: &str, keep: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == keep {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with(prefix)
        {
            let _ = fs::remove_file(&path);
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn strip_extended_path_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn is_transient_theme_path(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.contains(r"\microsoft\windows\themes\") || lower.contains("transcodedwallpaper") {
        return true;
    }
    path.extension().is_none()
}

fn detect_image_extension(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "jpg"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else {
        "jpg"
    }
}

fn normalize_image_to_still(
    src: &Path,
    sync_dir: &Path,
    slug: &str,
    generation: u64,
) -> Result<PathBuf, String> {
    fs::create_dir_all(sync_dir).map_err(|e| {
        format!(
            "failed to create static sync dir `{}`: {e}",
            sync_dir.display()
        )
    })?;
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let prefix = format!("still_{slug}_");

    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp") {
        let dest = sync_dir.join(format!("{prefix}{generation}.{ext}"));
        fs::copy(src, &dest)
            .map_err(|e| format!("failed to copy image still `{}`: {e}", src.display()))?;
        cleanup_old_stills(sync_dir, &prefix, &dest);
        return Ok(dest);
    }

    // Re-encode `.webp`, `.gif` (frame 0), or extensionless images to PNG for Windows Shell/WinRT.
    let img =
        image::open(src).map_err(|e| format!("failed to decode image `{}`: {e}", src.display()))?;
    let dest = sync_dir.join(format!("{prefix}{generation}.png"));
    img.save(&dest)
        .map_err(|e| format!("failed to encode PNG still `{}`: {e}", dest.display()))?;
    cleanup_old_stills(sync_dir, &prefix, &dest);
    Ok(dest)
}

fn resolve_project_preview(wallpaper_path: &Path) -> Option<PathBuf> {
    if !wallpaper_path.is_dir() {
        return None;
    }
    let proj = WallpaperProject::load_or_infer_from_dir(wallpaper_path)?;
    let preview = proj.preview.as_deref()?.trim();
    if preview.is_empty() {
        return None;
    }
    let candidate = wallpaper_path.join(preview);
    candidate.is_file().then_some(candidate)
}

fn is_image_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif"
            )
        })
}

fn resolve_preset_target(preset_dir: &Path) -> Option<PathBuf> {
    let proj = WallpaperProject::load_from_dir(preset_dir).ok()?;
    let hint = proj
        .preset_target()
        .or_else(|| (!proj.file.trim().is_empty()).then_some(proj.file.as_str()))?
        .trim();
    let direct = PathBuf::from(hint);
    if direct.exists() {
        return Some(if direct.is_file() {
            direct.parent().unwrap_or(&direct).to_path_buf()
        } else {
            direct
        });
    }
    // Check sibling Workshop directory (e.g. `...\workshop\content\431960\<id>`).
    let workshop_id = Path::new(hint)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or(hint);
    if let Some(parent) = preset_dir.parent() {
        let sibling = parent.join(workshop_id);
        if sibling.is_dir() && sibling != preset_dir {
            return Some(sibling);
        }
    }
    None
}

fn classify_wallpaper(path: &Path) -> WallpaperType {
    if frame_scene::is_music_wallpaper_dir(path) {
        return WallpaperType::Music;
    }
    if path.is_dir() {
        if let Some(proj) = WallpaperProject::load_or_infer_from_dir(path) {
            return proj.wallpaper_type();
        }
        return WallpaperType::Other(String::new());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pkg" => WallpaperType::Scene,
        "mp4" | "webm" | "mkv" | "mov" | "avi" | "wmv" | "m4v" => WallpaperType::Video,
        "png" | "jpg" | "jpeg" | "bmp" | "webp" | "gif" => {
            WallpaperType::Other("image".to_string())
        }
        "html" | "htm" => WallpaperType::Web,
        "exe" => WallpaperType::Application,
        _ => {
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().ends_with(".model3.json"))
            {
                WallpaperType::Live2D
            } else {
                WallpaperType::Other(ext)
            }
        }
    }
}

fn run_child_with_timeout(mut cmd: Command, timeout: Duration) -> Result<(), String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("failed to spawn capture helper: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("capture helper exited with {status}"))
                };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("capture helper timed out".to_string());
                }
                thread::sleep(Duration::from_millis(30));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("capture helper wait failed: {e}"));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn capture_still_for_wallpaper(
    wallpaper_path: &Path,
    monitor_key: &str,
    generation: u64,
    width: u32,
    height: u32,
    worker_exe: &Path,
    snapshot: &StaticSyncSettingsSnapshot,
    sync_dir: &Path,
) -> Result<Option<PathBuf>, String> {
    if !wallpaper_path.exists() {
        return Ok(None);
    }
    fs::create_dir_all(sync_dir).map_err(|e| {
        format!(
            "failed to create static sync dir `{}`: {e}",
            sync_dir.display()
        )
    })?;

    let slug = sanitize_monitor_slug(monitor_key);
    let prefix = format!("still_{slug}_");
    let raw_ty = classify_wallpaper(wallpaper_path);
    let (effective_path, effective_ty, preset_dir) = if raw_ty == WallpaperType::Preset {
        if let Some(target) = resolve_preset_target(wallpaper_path) {
            let t = classify_wallpaper(&target);
            (target, t, Some(wallpaper_path.to_path_buf()))
        } else {
            (wallpaper_path.to_path_buf(), raw_ty, None)
        }
    } else {
        (wallpaper_path.to_path_buf(), raw_ty, None)
    };

    match effective_ty {
        WallpaperType::Video | WallpaperType::Other(_) => {
            let media_file = if effective_path.is_file() {
                Some(effective_path.clone())
            } else {
                WallpaperProject::load_or_infer_from_dir(&effective_path).and_then(|p| {
                    let f = effective_path.join(p.file.trim());
                    f.is_file().then_some(f)
                })
            };
            if let Some(mfile) = media_file {
                if is_image_file(&mfile) {
                    return normalize_image_to_still(&mfile, sync_dir, &slug, generation).map(Some);
                }
                if effective_ty == WallpaperType::Video {
                    let out_jpg = sync_dir.join(format!("{prefix}{generation}.jpg"));
                    if worker_exe.is_file() {
                        let mut cmd = Command::new(worker_exe);
                        cmd.arg("video-thumb")
                            .arg(&mfile)
                            .arg(&out_jpg)
                            .arg("--max-width")
                            .arg("0");
                        if run_child_with_timeout(cmd, VIDEO_CAPTURE_TIMEOUT).is_ok()
                            && out_jpg.is_file()
                        {
                            cleanup_old_stills(sync_dir, &prefix, &out_jpg);
                            return Ok(Some(out_jpg));
                        }
                        let _ = fs::remove_file(&out_jpg);
                    }
                    // Fallback: built-in Windows Media Foundation frame extractor.
                    if let Some(rgb) = crate::protocol::extract_video_frame_mf(&mfile) {
                        let out_png = sync_dir.join(format!("{prefix}{generation}.png"));
                        if rgb.save(&out_png).is_ok() {
                            cleanup_old_stills(sync_dir, &prefix, &out_png);
                            return Ok(Some(out_png));
                        }
                    }
                }
            }
        }
        WallpaperType::Scene => {
            if worker_exe.is_file() {
                let out_png = sync_dir.join(format!("{prefix}{generation}.png"));
                let mut cmd = Command::new(worker_exe);
                cmd.arg("render-scene")
                    .arg(&effective_path)
                    .arg("--out")
                    .arg(&out_png)
                    .arg("--size")
                    .arg(format!("{width}x{height}"))
                    .arg("--time")
                    .arg("1.0")
                    .arg("--skip-text")
                    .arg("--use-saved-props");
                if let Some(ref assets) = snapshot.we_assets_override {
                    cmd.arg("--we-assets").arg(assets);
                }
                if let Some(ref pdir) = preset_dir {
                    cmd.arg("--preset-dir").arg(pdir);
                }
                if snapshot.high_perf_gpu {
                    cmd.arg("--high-perf");
                }
                if run_child_with_timeout(cmd, SCENE_CAPTURE_TIMEOUT).is_ok() && out_png.is_file() {
                    cleanup_old_stills(sync_dir, &prefix, &out_png);
                    return Ok(Some(out_png));
                }
                let _ = fs::remove_file(&out_png);
            }
        }
        WallpaperType::Live2D => {
            if worker_exe.is_file() {
                let out_png = sync_dir.join(format!("{prefix}{generation}.png"));
                let mut cmd = Command::new(worker_exe);
                cmd.arg("render-live2d")
                    .arg(&effective_path)
                    .arg("--out")
                    .arg(&out_png)
                    .arg("--size")
                    .arg(format!("{width}x{height}"))
                    .arg("--time")
                    .arg("0.5");
                if run_child_with_timeout(cmd, LIVE2D_CAPTURE_TIMEOUT).is_ok() && out_png.is_file()
                {
                    cleanup_old_stills(sync_dir, &prefix, &out_png);
                    return Ok(Some(out_png));
                }
                let _ = fs::remove_file(&out_png);
            }
        }
        WallpaperType::Music => {
            // Dynamic Now Playing overlay has no meaningful static still.
            return Ok(None);
        }
        WallpaperType::Web | WallpaperType::Application | WallpaperType::Preset => {}
    }

    // Fallback for Web, Application, or failed captures: use `project.json` preview image.
    if let Some(preview) =
        resolve_project_preview(wallpaper_path).or_else(|| resolve_project_preview(&effective_path))
    {
        return normalize_image_to_still(&preview, sync_dir, &slug, generation).map(Some);
    }

    Ok(None)
}

fn create_desktop_wallpaper_com() -> Result<IDesktopWallpaper, String> {
    // SAFETY: COM is initialized as STA on the worker thread; creates the standard Windows Shell
    // `DesktopWallpaper` COM class.
    unsafe { CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL) }
        .map_err(|e| format!("CoCreateInstance(DesktopWallpaper) failed: {e}"))
}

/// The file of the picture Windows shows on the desktop.
#[must_use]
pub fn windows_wallpaper() -> Option<PathBuf> {
    query_spi_desktop_wallpaper()
}

fn query_spi_desktop_wallpaper() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: `buf` is a writable UTF-16 buffer of `buf.len()` `u16` elements for `SPI_GETDESKWALLPAPER`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr().cast()),
            Default::default(),
        )
    };
    if ok.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]);
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn set_spi_desktop_wallpaper(path: &Path) -> Result<(), String> {
    let clean = strip_extended_path_prefix(path);
    let wide = to_wide_null(&clean.to_string_lossy());
    // SAFETY: `wide` is a NUL-terminated UTF-16 path valid for the duration of `SystemParametersInfoW`.
    unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            Some(wide.as_ptr().cast_mut().cast()),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    }
    .map_err(|e| format!("SystemParametersInfoW(SPI_SETDESKWALLPAPER) failed: {e}"))
}

fn preserve_backup_copy_if_transient(src: &Path, sync_dir: &Path, slot_label: &str) -> PathBuf {
    if !src.is_file() || !is_transient_theme_path(src) {
        return src.to_path_buf();
    }
    let _ = fs::create_dir_all(sync_dir);
    if let Ok(img) = image::open(src) {
        let dest = sync_dir.join(format!("backup_{slot_label}.png"));
        if img.save(&dest).is_ok() {
            return dest;
        }
    }
    if let Ok(bytes) = fs::read(src) {
        let ext = detect_image_extension(&bytes);
        let dest = sync_dir.join(format!("backup_{slot_label}.{ext}"));
        if fs::write(&dest, bytes).is_ok() {
            return dest;
        }
    }
    src.to_path_buf()
}

fn ensure_desktop_backup(
    dw: Option<&IDesktopWallpaper>,
    backup_path: &Path,
    sync_dir: &Path,
) -> Result<StaticWallpaperBackup, String> {
    let mut backup = StaticWallpaperBackup::load_or_default(backup_path);
    if backup.desktop_saved {
        return Ok(backup);
    }

    backup.desktop_monitors.clear();
    if let Some(dw) = dw {
        // SAFETY: `dw` is a valid `IDesktopWallpaper` COM interface pointer.
        if let Ok(pos) = unsafe { dw.GetPosition() } {
            backup.desktop_position = Some(pos.0);
        }
        // SAFETY: `dw` is a valid `IDesktopWallpaper` COM interface pointer.
        if let Ok(count) = unsafe { dw.GetMonitorDevicePathCount() } {
            for idx in 0..count {
                // SAFETY: `idx < count` on valid `IDesktopWallpaper`.
                let Ok(raw_id) = (unsafe { dw.GetMonitorDevicePathAt(idx) }) else {
                    continue;
                };
                let id_guard = CoTaskMemStr(raw_id);
                let mon_id = id_guard.to_string_lossy();
                if mon_id.is_empty() {
                    continue;
                }
                let wide_id = to_wide_null(&mon_id);
                // SAFETY: `wide_id` is NUL-terminated UTF-16; returned `PWSTR` is freed by `CoTaskMemStr`.
                if let Ok(raw_wp) = unsafe { dw.GetWallpaper(PCWSTR(wide_id.as_ptr())) } {
                    let wp_guard = CoTaskMemStr(raw_wp);
                    let wp_str = wp_guard.to_string_lossy();
                    if !wp_str.trim().is_empty() {
                        let preserved = preserve_backup_copy_if_transient(
                            Path::new(wp_str.trim()),
                            sync_dir,
                            &format!("desktop_{idx}"),
                        );
                        backup.desktop_monitors.insert(mon_id, preserved);
                    }
                }
            }
        }
    }

    if let Some(global) = query_spi_desktop_wallpaper() {
        backup.desktop_global_path = Some(preserve_backup_copy_if_transient(
            &global,
            sync_dir,
            "desktop_global",
        ));
    }

    backup.desktop_saved = true;
    backup.save(backup_path)?;
    Ok(backup)
}

fn find_desktop_wallpaper_monitor_id(dw: &IDesktopWallpaper, monitor_key: &str) -> Option<String> {
    let monitors = enumerate_monitors().ok()?;
    let target = monitors
        .iter()
        .find(|m| m.device_name.eq_ignore_ascii_case(monitor_key))?;
    let target_rect = RECT {
        left: target.bounds.left,
        top: target.bounds.top,
        right: target.bounds.right,
        bottom: target.bounds.bottom,
    };

    // SAFETY: `dw` is a valid `IDesktopWallpaper` COM interface pointer.
    let count = unsafe { dw.GetMonitorDevicePathCount() }.ok()?;
    for idx in 0..count {
        // SAFETY: `idx < count` on valid `IDesktopWallpaper`.
        let Ok(raw_id) = (unsafe { dw.GetMonitorDevicePathAt(idx) }) else {
            continue;
        };
        let id_guard = CoTaskMemStr(raw_id);
        let mon_id = id_guard.to_string_lossy();
        if mon_id.is_empty() {
            continue;
        }
        let wide_id = to_wide_null(&mon_id);
        // SAFETY: `wide_id` is NUL-terminated UTF-16 valid for `GetMonitorRECT`.
        if let Ok(r) = unsafe { dw.GetMonitorRECT(PCWSTR(wide_id.as_ptr())) }
            && r.left == target_rect.left
            && r.top == target_rect.top
            && r.right == target_rect.right
            && r.bottom == target_rect.bottom
        {
            return Some(mon_id);
        }
    }
    None
}

fn sync_virtual_desktops(
    dw: &IDesktopWallpaper,
    mut backup: StaticWallpaperBackup,
    backup_path: &Path,
    target: &Path,
    cache: &Path,
) -> Result<(), String> {
    // Task View accepts one picture per desktop. Never flatten a multi-monitor layout.
    // SAFETY: dw is a live COM object on the sync STA.
    if unsafe { dw.GetMonitorDevicePathCount() }.ok() != Some(1)
        || backup.desktop_monitors.len() > 1
    {
        return Ok(());
    }
    let Some(original) = backup
        .desktop_global_path
        .as_deref()
        .filter(|p| p.is_file())
    else {
        return Ok(());
    };
    if let Some(apply) =
        virtual_desktops::plan(original, target, cache).map_err(|e| e.to_string())?
    {
        if !backup.task_view_saved {
            backup.task_view_saved = true;
            backup.save(backup_path)?;
        }
        apply().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn apply_desktop_wallpaper(
    monitor_key: &str,
    image_path: &Path,
    display_mode: &str,
    backup_path: &Path,
    sync_dir: &Path,
) -> Result<(), String> {
    let clean = strip_extended_path_prefix(image_path);
    let wide_path = to_wide_null(&clean.to_string_lossy());

    match create_desktop_wallpaper_com() {
        Ok(dw) => {
            let backup = ensure_desktop_backup(Some(&dw), backup_path, sync_dir)?;
            let apply_all = monitor_key == "default" || display_mode != "per_monitor";
            let sync_task_view = || {
                if let Err(err) = sync_virtual_desktops(&dw, backup, backup_path, &clean, sync_dir)
                {
                    tracing::debug!("Task View wallpaper sync unavailable: {err}");
                }
            };
            if apply_all {
                let desired_pos = if display_mode.eq_ignore_ascii_case("span") {
                    DWPOS_SPAN
                } else {
                    DWPOS_FILL
                };
                // SAFETY: `dw` is a valid `IDesktopWallpaper` COM object.
                let _ = unsafe { dw.SetPosition(desired_pos) };
                // SAFETY: Null monitor ID sets all monitors; `wide_path` is NUL-terminated UTF-16.
                unsafe { dw.SetWallpaper(PCWSTR::null(), PCWSTR(wide_path.as_ptr())) }
                    .map_err(|e| format!("IDesktopWallpaper::SetWallpaper(all) failed: {e}"))?;
                sync_task_view();
                return Ok(());
            }

            if let Some(mon_id) = find_desktop_wallpaper_monitor_id(&dw, monitor_key) {
                // Ensure per-monitor wallpapers are not forced into span mode.
                // SAFETY: `dw` is a valid `IDesktopWallpaper` COM object.
                if let Ok(cur_pos) = unsafe { dw.GetPosition() }
                    && cur_pos == DWPOS_SPAN
                {
                    // SAFETY: Switches away from span to fill for per-monitor images.
                    let _ = unsafe { dw.SetPosition(DWPOS_FILL) };
                }
                let wide_mon = to_wide_null(&mon_id);
                // SAFETY: Both `wide_mon` and `wide_path` are valid NUL-terminated UTF-16 strings.
                unsafe { dw.SetWallpaper(PCWSTR(wide_mon.as_ptr()), PCWSTR(wide_path.as_ptr())) }
                    .map_err(|e| {
                    format!("IDesktopWallpaper::SetWallpaper({monitor_key}) failed: {e}")
                })?;
                sync_task_view();
                return Ok(());
            }

            // If monitor ID could not be matched (e.g. disconnected display), set all monitors cleanly.
            // SAFETY: Null monitor ID applies globally; `wide_path` is NUL-terminated UTF-16.
            unsafe { dw.SetWallpaper(PCWSTR::null(), PCWSTR(wide_path.as_ptr())) }
                .map_err(|e| format!("IDesktopWallpaper::SetWallpaper(fallback) failed: {e}"))?;
            sync_task_view();
            Ok(())
        }
        Err(com_err) => {
            tracing::debug!("{com_err}; falling back to SystemParametersInfoW");
            ensure_desktop_backup(None, backup_path, sync_dir)?;
            set_spi_desktop_wallpaper(&clean)
        }
    }
}

fn restore_desktop_wallpaper(backup_path: &Path) -> Result<(), String> {
    let mut backup = StaticWallpaperBackup::load_or_default(backup_path);
    if !backup.desktop_saved {
        return Ok(());
    }

    let mut restored_any = false;
    if let Ok(dw) = create_desktop_wallpaper_com() {
        if let Some(pos) = backup.desktop_position {
            // SAFETY: Restores the previously queried `DESKTOP_WALLPAPER_POSITION` value.
            let _ = unsafe { dw.SetPosition(DESKTOP_WALLPAPER_POSITION(pos)) };
        }
        for (mon_id, wp_path) in &backup.desktop_monitors {
            if !wp_path.is_file() {
                continue;
            }
            let wide_mon = to_wide_null(mon_id);
            let clean = strip_extended_path_prefix(wp_path);
            let wide_wp = to_wide_null(&clean.to_string_lossy());
            // SAFETY: Both strings are NUL-terminated UTF-16 valid for `SetWallpaper`.
            if unsafe { dw.SetWallpaper(PCWSTR(wide_mon.as_ptr()), PCWSTR(wide_wp.as_ptr())) }
                .is_ok()
            {
                restored_any = true;
            }
        }
    }

    if !restored_any
        && let Some(ref global_wp) = backup.desktop_global_path
        && global_wp.is_file()
    {
        set_spi_desktop_wallpaper(global_wp)?;
    }

    if backup.task_view_saved {
        let original = backup
            .desktop_global_path
            .as_deref()
            .filter(|p| p.is_file())
            .ok_or("missing original Task View picture")?;
        let cache = static_sync_dir();
        if let Some(restore) =
            virtual_desktops::plan(original, original, &cache).map_err(|e| e.to_string())?
        {
            restore().map_err(|e| format!("Task View restore failed: {e}"))?;
        }
        backup.task_view_saved = false;
    }

    backup.desktop_saved = false;
    backup.desktop_position = None;
    backup.desktop_global_path = None;
    backup.desktop_monitors.clear();
    backup.save(backup_path)
}

fn await_async_operation<T>(op: IAsyncOperation<T>, timeout: Duration) -> Result<T, String>
where
    T: windows::core::RuntimeType + 'static,
{
    let deadline = Instant::now() + timeout;
    loop {
        match op.Status() {
            Ok(AsyncStatus::Completed) => {
                return op
                    .GetResults()
                    .map_err(|e| format!("WinRT async operation failed: {e}"));
            }
            Ok(AsyncStatus::Started) => {
                if Instant::now() >= deadline {
                    let _ = op.Cancel();
                    return Err("WinRT async operation timed out".to_string());
                }
                thread::sleep(Duration::from_millis(15));
            }
            Ok(status) => {
                return Err(format!(
                    "WinRT async operation ended with status {status:?}"
                ));
            }
            Err(e) => return Err(format!("WinRT async status query failed: {e}")),
        }
    }
}

fn await_async_action(action: IAsyncAction, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match action.Status() {
            Ok(AsyncStatus::Completed) => {
                return action
                    .GetResults()
                    .map_err(|e| format!("WinRT async action failed: {e}"));
            }
            Ok(AsyncStatus::Started) => {
                if Instant::now() >= deadline {
                    let _ = action.Cancel();
                    return Err("WinRT async action timed out".to_string());
                }
                thread::sleep(Duration::from_millis(15));
            }
            Ok(status) => return Err(format!("WinRT async action ended with status {status:?}")),
            Err(e) => return Err(format!("WinRT async action status query failed: {e}")),
        }
    }
}

fn backup_current_lockscreen_mta(sync_dir: &Path) -> Option<PathBuf> {
    let stream = LockScreen::GetImageStream().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > MAX_LOCKSCREEN_BACKUP_BYTES {
        return None;
    }
    let len = size as u32;
    let input = stream.GetInputStreamAt(0).ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let load_op = reader.LoadAsync(len).ok()?;
    let deadline = Instant::now() + WINRT_ASYNC_TIMEOUT;
    let loaded = loop {
        match load_op.Status() {
            Ok(AsyncStatus::Completed) => break load_op.GetResults().ok()?,
            Ok(AsyncStatus::Started) => {
                if Instant::now() >= deadline {
                    let _ = load_op.Cancel();
                    return None;
                }
                thread::sleep(Duration::from_millis(15));
            }
            _ => return None,
        }
    };
    if loaded == 0 {
        return None;
    }
    let mut bytes = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    let _ = fs::create_dir_all(sync_dir);
    let ext = detect_image_extension(&bytes);
    let dest = sync_dir.join(format!("backup_lockscreen.{ext}"));
    fs::write(&dest, &bytes).ok()?;
    Some(dest)
}

fn set_lockscreen_image_mta(image_path: &Path) -> Result<(), String> {
    let clean = strip_extended_path_prefix(image_path);
    let hpath = HSTRING::from(clean.as_os_str());
    let file_op = StorageFile::GetFileFromPathAsync(&hpath)
        .map_err(|e| format!("StorageFile::GetFileFromPathAsync failed: {e}"))?;
    let file = await_async_operation(file_op, WINRT_ASYNC_TIMEOUT)?;
    let set_action = LockScreen::SetImageFileAsync(&file)
        .map_err(|e| format!("LockScreen::SetImageFileAsync failed: {e}"))?;
    await_async_action(set_action, WINRT_ASYNC_TIMEOUT)
}

fn apply_lockscreen_wallpaper(
    image_path: &Path,
    backup_path: &Path,
    sync_dir: &Path,
) -> Result<(), String> {
    let image_owned = image_path.to_path_buf();
    let backup_owned = backup_path.to_path_buf();
    let sync_owned = sync_dir.to_path_buf();

    // Run WinRT LockScreen APIs on a short-lived MTA thread so STA COM on the worker never blocks.
    thread::spawn(move || {
        let _mta = ComGuard::init_mta();
        let mut backup = StaticWallpaperBackup::load_or_default(&backup_owned);
        if !backup.lockscreen_saved {
            backup.lockscreen_backup_file = backup_current_lockscreen_mta(&sync_owned);
            backup.lockscreen_saved = true;
            let _ = backup.save(&backup_owned);
        }
        set_lockscreen_image_mta(&image_owned)
    })
    .join()
    .map_err(|_| "lock screen worker thread panicked".to_string())?
}

fn restore_lockscreen_wallpaper(backup_path: &Path) -> Result<(), String> {
    let backup_owned = backup_path.to_path_buf();
    thread::spawn(move || {
        let _mta = ComGuard::init_mta();
        let mut backup = StaticWallpaperBackup::load_or_default(&backup_owned);
        if !backup.lockscreen_saved {
            return Ok(());
        }
        if let Some(ref file) = backup.lockscreen_backup_file
            && file.is_file()
        {
            set_lockscreen_image_mta(file)?;
        }
        backup.lockscreen_saved = false;
        backup.lockscreen_backup_file = None;
        let _ = backup.save(&backup_owned);
        Ok(())
    })
    .join()
    .map_err(|_| "lock screen restore thread panicked".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_roundtrips_atomically() {
        let dir = std::env::temp_dir().join(format!("frame_sw_backup_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("backup.json");

        let mut backup = StaticWallpaperBackup {
            desktop_saved: true,
            task_view_saved: true,
            desktop_position: Some(DWPOS_FILL.0),
            desktop_global_path: Some(PathBuf::from(r"C:\Windows\Web\Wallpaper\Windows\img0.jpg")),
            desktop_monitors: BTreeMap::new(),
            lockscreen_saved: true,
            lockscreen_backup_file: Some(dir.join("backup_lockscreen.jpg")),
        };
        backup.desktop_monitors.insert(
            r"\\?\DISPLAY#TEST#1".to_string(),
            PathBuf::from(r"C:\Wallpapers\original.png"),
        );

        backup.save(&path).expect("save backup");
        let loaded = StaticWallpaperBackup::load_or_default(&path);
        assert_eq!(loaded, backup);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_image_extensions_from_magic_bytes() {
        assert_eq!(
            detect_image_extension(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0]),
            "png"
        );
        assert_eq!(detect_image_extension(&[0xFF, 0xD8, 0xFF, 0xE0]), "jpg");
        assert_eq!(detect_image_extension(b"BM\x00\x00"), "bmp");
        assert_eq!(detect_image_extension(b"unknown"), "jpg");
    }

    #[test]
    fn recognizes_transient_windows_theme_paths() {
        assert!(is_transient_theme_path(Path::new(
            r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Themes\TranscodedWallpaper"
        )));
        assert!(is_transient_theme_path(Path::new(
            r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Themes\CachedFiles\CachedImage_1920_1080_POS4.jpg"
        )));
        assert!(!is_transient_theme_path(Path::new(
            r"C:\Windows\Web\Wallpaper\Windows\img0.jpg"
        )));
    }

    #[test]
    fn strips_extended_length_win32_prefixes() {
        assert_eq!(
            strip_extended_path_prefix(Path::new(r"\\?\C:\foo\bar.png")),
            PathBuf::from(r"C:\foo\bar.png")
        );
        assert_eq!(
            strip_extended_path_prefix(Path::new(r"\\?\UNC\server\share\a.jpg")),
            PathBuf::from(r"\\server\share\a.jpg")
        );
        assert_eq!(
            strip_extended_path_prefix(Path::new(r"C:\plain\img.jpg")),
            PathBuf::from(r"C:\plain\img.jpg")
        );
    }

    #[test]
    fn normalizes_image_still_and_prunes_stale_generations() {
        let dir = std::env::temp_dir().join(format!("frame_sw_still_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let src_png = dir.join("sample.png");
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([12, 34, 56]));
        img.save(&src_png).expect("save sample png");

        let first = normalize_image_to_still(&src_png, &dir, "display1", 1).expect("first still");
        assert!(first.is_file());
        let second = normalize_image_to_still(&src_png, &dir, "display1", 2).expect("second still");
        assert!(second.is_file());
        assert!(!first.exists(), "stale still should be pruned");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn desktop_wallpaper_com_read_only_query_succeeds() {
        let _sta = ComGuard::init_sta();
        if let Ok(dw) = create_desktop_wallpaper_com() {
            // SAFETY: Valid read-only query on `IDesktopWallpaper`.
            if let Ok(count) = unsafe { dw.GetMonitorDevicePathCount() } {
                assert!(count >= 1, "expected at least one display");
            }
            // SAFETY: Valid read-only position query on `IDesktopWallpaper`.
            if let Ok(pos) = unsafe { dw.GetPosition() } {
                assert!((0..=5).contains(&pos.0));
            }
        }
        // Exercise WinRT LockScreen read-only stream query on MTA (no modifications).
        let _ = thread::spawn(|| {
            let _mta = ComGuard::init_mta();
            let _ = LockScreen::GetImageStream();
        })
        .join();
    }
}
