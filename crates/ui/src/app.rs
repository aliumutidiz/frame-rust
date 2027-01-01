//! Desktop UI application controller uniting the on-demand WebView2 window,
//! native Windows system tray icon, library scanner, persistent settings, and
//! [`WallpaperSupervisor`].

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
#[cfg(windows)]
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use frame_desktop_host::{
    SystemTrayIcon, TrayCommand, TrayLabels, enable_per_monitor_dpi_awareness, enumerate_monitors,
    trim_process_working_set,
};
use frame_scene::{
    AppSettings, MONITOR_PLAYLIST_ALL, MONITOR_PLAYLIST_OFF, MonitorPlaylistConfig,
    PLAYLIST_FAVORITES, YouTubeQuality, ensure_music_wallpaper_dir,
    is_single_wallpaper_project_dir, normalize_wallpaper_key, scan_wallpaper_library,
};
#[cfg(windows)]
use windows::Win32::Globalization::GetUserDefaultUILanguage;
#[cfg(windows)]
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::{DragDropEvent, Rect, Theme, WebContext, WebView, WebViewBuilder};
#[cfg(windows)]
use wry::{MemoryUsageLevel, WebViewBuilderExtWindows, WebViewExtWindows};

use crate::catalog::{install_catalog_wallpaper, list_free_catalog};
use crate::hotkeys::{GlobalHotkeys, HotkeyAction};
use crate::i18n::{tr_fmt, tr_or};
use crate::instance::SingleInstanceGuard;
use crate::ipc::{
    UiRequest, UiSettingsDto, UiStateSnapshot, UiToast, UiTrial, UiWallpaperItem,
    build_library_items, build_monitor_items, is_managed_deletable_path, resolve_existing_dir,
};
use crate::measure::{Measured, measure};
#[cfg(target_os = "linux")]
use crate::protocol::is_trusted_ui_url;
#[cfg(windows)]
use crate::protocol::serve_ui_request;
use crate::protocol::{PreviewRegistry, TRAY_LOGO_PNG, UI_ENTRY_URL, UI_PROTOCOL_SCHEME};
use crate::recents::Recents;
use crate::shuffle::{ShuffleRounds, WHOLE_LIBRARY};
use crate::sources::{
    ExternalDownloadProgress, ExternalSourcePageResult, download_external_wallpaper_with_progress,
    fetch_external_source_page,
};
use crate::supervisor::WallpaperSupervisor;
use crate::supervisor::connected_monitors;
use crate::updater::{
    CURRENT_VERSION, UpdateCheckResult, UpdateDownloadProgress, check_for_updates,
    download_msi_with_progress, is_portable_install, launch_detached_msi_upgrade, newest_installer,
};
use crate::we_import::{Known, merge, read_lists};
#[cfg(target_os = "linux")]
use crate::window::{
    ComApartmentGuard, MemoryUsageLevel, WebViewBuilderCompat as _, WebViewCompat as _,
};
use crate::window::{
    UiWindow, WindowSyncEvent, WindowsAccentPalette, pick_folder_dialog, pick_music_file_dialog,
    pick_wallpaper_file_dialog, pump_thread_messages, read_windows_accent_palette,
    wait_for_ui_messages_or_event,
};
use crate::workshop::{
    WorkshopFolderWatcher, WorkshopPageResult, detect_workshop_dir, fetch_workshop_page,
    open_external_uri, open_in_browser, open_in_steam_client,
};
use crate::youtube::{
    YouTubeDownloadOutcome, YouTubeDownloadProgress, YouTubeDownloadRequest, YouTubePreview,
    YouTubeToolStatus, check_ytdlp_status, download_youtube_wallpaper_with_progress,
    probe_youtube_url, save_youtube_stream_wallpaper,
};

#[cfg(windows)]
#[path = "app_displays.rs"]
mod displays;
#[path = "app_favorites.rs"]
mod favorites;
#[path = "app_browse.rs"]
mod picker;
#[path = "app_recents.rs"]
mod recent;
#[cfg(windows)]
#[path = "app_tray.rs"]
mod tray_menu;
#[path = "app_trial.rs"]
mod trying;
#[path = "app_upkeep.rs"]
mod upkeep;
#[cfg(windows)]
#[path = "app_widgets.rs"]
mod widgets_tab;

/// Longest time between two looks at the rotation timers; listing the monitors has a cost.
const ROTATION_CHECK_INTERVAL: Duration = Duration::from_secs(10);

/// Startup configuration for [`UiApp`].
#[derive(Debug, Clone)]
pub struct UiAppConfig {
    /// Start hidden in the system tray without creating the WebView2 UI window yet.
    pub start_minimized: bool,
    /// Enable WebView2 DevTools (`F12`) for UI debugging.
    pub devtools: bool,
    /// Auto-resume the saved default wallpaper from `settings.json` on startup.
    pub auto_resume: bool,
    /// Optional time limit in seconds (useful for automated smoke tests).
    pub max_seconds: Option<u64>,
    /// Override path for `settings.json` (defaults to `%APPDATA%\frame-rust\settings.json`).
    pub config_path: Option<PathBuf>,
}

impl Default for UiAppConfig {
    fn default() -> Self {
        Self {
            start_minimized: false,
            devtools: false,
            auto_resume: true,
            max_seconds: None,
            config_path: None,
        }
    }
}

/// RAII OLE STA apartment guard required by WebView2 and native Win32 OLE Drag & Drop
/// (`RegisterDragDrop` inside `wry`'s `with_drag_drop_handler` requires `OleInitialize`,
/// not plain `CoInitializeEx`, or drag-and-drop silently fails with `E_OUTOFMEMORY`).
#[cfg(windows)]
struct ComApartmentGuard {
    uninit: bool,
}

#[cfg(windows)]
impl ComApartmentGuard {
    fn init_sta() -> Self {
        // SAFETY: Initializing single-threaded OLE/COM apartment on the UI thread.
        let hr = unsafe { OleInitialize(None) };
        Self { uninit: hr.is_ok() }
    }
}

#[cfg(windows)]
impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: Matches successful `OleInitialize` on this same thread.
            unsafe {
                OleUninitialize();
            }
        }
    }
}

/// Active WebView2 UI window session.
///
/// Field drop order is critical: `webview` MUST drop before `_web_context` and `window` so
/// WebView2 detaches cleanly before the parent Win32 HWND is destroyed. Dropping `UiSession`
/// frees 100% of UI browser memory while the tray icon and live wallpaper worker remain running.
struct UiSession {
    webview: Rc<WebView>,
    _web_context: WebContext,
    window: UiWindow,
    webview_visible: bool,
    last_bounds: (u32, u32),
    opened_at: Instant,
    did_initial_trim: bool,
    drag_active: Arc<AtomicBool>,
    drag_dirty: Arc<AtomicBool>,
}

#[cfg(target_os = "linux")]
fn ui_webview_data_dir() -> PathBuf {
    let base = frame_scene::linux_paths::cache_home().unwrap_or_else(|| {
        tracing::warn!("HOME is not set; keeping web view data under the temporary directory");
        std::env::temp_dir()
    });
    base.join("frame-rust").join("ui-webview")
}

#[cfg(windows)]
fn ui_webview_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("frame-rust").join("webview-ui")
}

impl Drop for UiSession {
    fn drop(&mut self) {
        // Release the `Rc<WebView>` clone held by `window` before `self.webview` drops.
        self.window.clear_live_resize_handler();
    }
}

/// Compact, memory-hardened WebView2 browser arguments kept strictly under 520 characters to stay
/// well below WebView2 Runtime 159+'s ~600-character `AdditionalBrowserArguments` limit (`0x80070490`).
const UI_BROWSER_ARGS: &str = "\
--disable-features=msWebOOUI,msPdfOOUI,BackForwardCache,Prerender2,PaintHolding,SpareRendererForSitePerProcess,msEdgeSidebarV2,msEdgeMiniMenu \
--disable-component-update \
--disable-sync \
--disable-extensions \
--renderer-process-limit=1 \
--num-raster-threads=2 \
--js-flags=--max-old-space-size=128,--optimize-for-size \
--force-gpu-mem-available-mb=128 \
--disk-cache-size=8388608";

impl UiSession {
    fn open(
        previews: PreviewRegistry,
        language: Arc<RwLock<String>>,
        ipc_inbox: Arc<Mutex<Vec<UiRequest>>>,
        devtools: bool,
    ) -> Result<Self, String> {
        let window = UiWindow::new(concat!("frame-rust ", env!("CARGO_PKG_VERSION")), 1360, 860)?;
        let (w, h) = window.client_size();
        let bounds = Rect {
            position: PhysicalPosition::new(0, 0).into(),
            size: PhysicalSize::new(w, h).into(),
        };

        let data_dir = ui_webview_data_dir();
        let _ = std::fs::create_dir_all(&data_dir);
        let mut web_context = WebContext::new(Some(data_dir));

        let ui_browser_args = UI_BROWSER_ARGS;

        let drag_active = Arc::new(AtomicBool::new(false));
        let drag_dirty = Arc::new(AtomicBool::new(false));
        let drag_active_cb = Arc::clone(&drag_active);
        let drag_dirty_cb = Arc::clone(&drag_dirty);
        let ipc_for_drop = Arc::clone(&ipc_inbox);

        let webview = WebViewBuilder::new_with_web_context(&mut web_context)
            .with_bounds(bounds)
            .with_background_color((28, 31, 36, 255))
            .with_devtools(devtools)
            .with_default_context_menus(devtools)
            .with_browser_accelerator_keys(devtools)
            .with_theme(Theme::Dark)
            .with_https_scheme(true)
            .with_additional_browser_args(ui_browser_args)
            .with_drag_drop_handler(move |ev| {
                match ev {
                    DragDropEvent::Enter { .. } => {
                        drag_active_cb.store(true, Ordering::Release);
                        drag_dirty_cb.store(true, Ordering::Release);
                    }
                    DragDropEvent::Leave => {
                        drag_active_cb.store(false, Ordering::Release);
                        drag_dirty_cb.store(true, Ordering::Release);
                    }
                    DragDropEvent::Drop { paths, .. } => {
                        drag_active_cb.store(false, Ordering::Release);
                        drag_dirty_cb.store(true, Ordering::Release);
                        let str_paths: Vec<String> = paths
                            .into_iter()
                            .map(|p| p.to_string_lossy().into_owned())
                            .collect();
                        if !str_paths.is_empty()
                            && let Ok(mut guard) = ipc_for_drop.lock()
                        {
                            guard.push(picker::drop_request(str_paths));
                        }
                    }
                    _ => {}
                }
                true
            })
            .with_ipc_handler(
                move |req| match serde_json::from_str::<UiRequest>(req.body()) {
                    #[cfg(target_os = "linux")]
                    _ if !is_trusted_ui_url(&req.uri().to_string()) => {
                        tracing::warn!("ignoring UI IPC from an untrusted page");
                    }
                    Ok(parsed) => {
                        if let Ok(mut guard) = ipc_inbox.lock() {
                            guard.push(parsed);
                        }
                    }
                    Err(err) => {
                        tracing::warn!("ignoring malformed UI IPC payload: {err}");
                    }
                },
            )
            .with_url(UI_ENTRY_URL);

        #[cfg(windows)]
        let webview = webview.with_asynchronous_custom_protocol(
            UI_PROTOCOL_SCHEME.to_string(),
            move |_id, req, responder| {
                let code = language
                    .read()
                    .ok()
                    .map_or_else(|| "en".to_string(), |guard| guard.clone());
                // A folder preview can read hundreds of megabytes or build a video thumbnail;
                // the window must not wait for that.
                if req.uri().path().starts_with("/browse/") || req.uri().path() == "/widget-desk" {
                    let previews = previews.clone();
                    std::thread::spawn(move || {
                        responder.respond(serve_ui_request(&previews, &code, &req));
                    });
                } else {
                    responder.respond(serve_ui_request(&previews, &code, &req));
                }
            },
        );
        // Served off the GTK thread: an uncached thumbnail can take seconds.
        #[cfg(target_os = "linux")]
        let webview = webview
            .with_asynchronous_custom_protocol(
                UI_PROTOCOL_SCHEME.to_string(),
                move |_id, req, responder| {
                    let code = language
                        .read()
                        .ok()
                        .map_or_else(|| "en".to_string(), |guard| guard.clone());
                    crate::window::serve_ui_request_async(previews.clone(), code, req, responder);
                },
            )
            .with_navigation_handler(|url| is_trusted_ui_url(&url))
            .with_clipboard(true);

        #[cfg(windows)]
        let webview = webview.build_as_child(&window);
        #[cfg(target_os = "linux")]
        let webview = window.build_webview(webview);
        let webview = webview.map_err(|e| format!("failed to initialize WebView2 UI: {e}"))?;

        let webview = Rc::new(webview);
        let wv_resize = Rc::clone(&webview);
        window.set_live_resize_handler(Box::new(move |rw, rh| {
            let b = Rect {
                position: PhysicalPosition::new(0, 0).into(),
                size: PhysicalSize::new(rw.max(1), rh.max(1)).into(),
            };
            let _ = wv_resize.set_bounds(b);
        }));

        Ok(Self {
            webview,
            _web_context: web_context,
            window,
            webview_visible: true,
            last_bounds: (w, h),
            opened_at: Instant::now(),
            did_initial_trim: false,
            drag_active,
            drag_dirty,
        })
    }

    fn reconcile_window_state(&mut self) {
        if !self.did_initial_trim && self.opened_at.elapsed() >= Duration::from_secs(3) {
            self.did_initial_trim = true;
            frame_desktop_host::trim_webview_children_working_sets();
        }
        match self.window.current_sync_state() {
            WindowSyncEvent::Minimized => {
                if self.webview_visible {
                    let _ = self.webview.set_visible(false);
                    let _ = self.webview.set_memory_usage_level(MemoryUsageLevel::Low);
                    frame_desktop_host::trim_webview_children_working_sets();
                    self.webview_visible = false;
                }
            }
            WindowSyncEvent::VisibleSized(width, height) => {
                let became_visible = !self.webview_visible;
                let size_changed = self.last_bounds != (width, height);
                if became_visible {
                    let _ = self
                        .webview
                        .set_memory_usage_level(MemoryUsageLevel::Normal);
                    let _ = self.webview.set_visible(true);
                    self.webview_visible = true;
                }
                if became_visible || size_changed {
                    let bounds = Rect {
                        position: PhysicalPosition::new(0, 0).into(),
                        size: PhysicalSize::new(width.max(1), height.max(1)).into(),
                    };
                    let _ = self.webview.set_bounds(bounds);
                    self.last_bounds = (width, height);
                }
            }
        }
    }

    fn push_state(&self, snapshot: &UiStateSnapshot) {
        let Ok(json) = serde_json::to_string(snapshot) else {
            return;
        };
        let script = format!("window.__frameReceiveState && window.__frameReceiveState({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    #[cfg(target_os = "linux")]
    fn push_setup(&self, notice: crate::linux::setup::SetupNotice) {
        let Ok(json) = serde_json::to_string(&notice) else {
            return;
        };
        let script = format!("window.__frameReceiveSetup && window.__frameReceiveSetup({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    /// Says in the window that the video engine cannot load with this graphics driver (#167).
    #[cfg(windows)]
    fn push_vulkan_notice(&self) {
        if frame_desktop_host::system::vulkan_is_outdated() {
            let _ = self.webview.evaluate_script(
                "window.__frameReceiveSetup && window.__frameReceiveSetup({state:'vulkanOutdated'});",
            );
        }
    }

    fn push_trial(&self, trial: Option<&UiTrial>) {
        let Ok(json) = serde_json::to_string(&trial) else {
            return;
        };
        let script = format!("window.__frameReceiveTrial && window.__frameReceiveTrial({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_status_only(&self, status: &crate::supervisor::SupervisorStatus) {
        let Ok(json) = serde_json::to_string(status) else {
            return;
        };
        let script = format!("window.__frameReceiveStatus && window.__frameReceiveStatus({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_workshop_page(&self, page: &WorkshopPageResult) {
        let Ok(json) = serde_json::to_string(page) else {
            return;
        };
        let script =
            format!("window.__frameReceiveWorkshop && window.__frameReceiveWorkshop({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_sound(&self, found: &[(String, bool)]) {
        let Ok(json) = serde_json::to_string(found) else {
            return;
        };
        let script = format!("window.__frameReceiveSound && window.__frameReceiveSound({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_measured(&self, found: &[(String, Measured)]) {
        let Ok(json) = serde_json::to_string(found) else {
            return;
        };
        let script =
            format!("window.__frameReceiveMeasured && window.__frameReceiveMeasured({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_external_page(&self, page: &ExternalSourcePageResult) {
        let Ok(json) = serde_json::to_string(page) else {
            return;
        };
        let script =
            format!("window.__frameReceiveExternal && window.__frameReceiveExternal({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_external_download_progress(&self, progress: &ExternalDownloadProgress) {
        let Ok(json) = serde_json::to_string(progress) else {
            return;
        };
        let script = format!(
            "window.__frameExternalDownloadProgress && window.__frameExternalDownloadProgress({json});"
        );
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_external_download_done(&self, id: &str, ok: bool) {
        let Ok(id_json) = serde_json::to_string(id) else {
            return;
        };
        let script = format!(
            "window.__frameExternalDownloadDone && window.__frameExternalDownloadDone({id_json}, {ok});"
        );
        let _ = self.webview.evaluate_script(&script);
    }

    fn flush_drag_indicator(&self) {
        if self.drag_dirty.swap(false, Ordering::AcqRel) {
            let active = self.drag_active.load(Ordering::Acquire);
            let script = format!("window.__frameDragState && window.__frameDragState({active});");
            let _ = self.webview.evaluate_script(&script);
        }
    }

    fn push_update_progress(&self, progress: &UpdateDownloadProgress) {
        let Ok(json) = serde_json::to_string(progress) else {
            return;
        };
        let script =
            format!("window.__frameUpdateProgress && window.__frameUpdateProgress({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_youtube_status(&self, status: &YouTubeToolStatus) {
        let Ok(json) = serde_json::to_string(status) else {
            return;
        };
        let script = format!("window.__frameYouTubeStatus && window.__frameYouTubeStatus({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_youtube_preview(&self, res: &Result<YouTubePreview, String>) {
        let payload = match res {
            Ok(preview) => serde_json::json!({ "ok": true, "preview": preview }),
            Err(err) => serde_json::json!({ "ok": false, "error": err }),
        };
        let Ok(json) = serde_json::to_string(&payload) else {
            return;
        };
        let script =
            format!("window.__frameYouTubePreview && window.__frameYouTubePreview({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_youtube_progress(&self, progress: &YouTubeDownloadProgress) {
        let Ok(json) = serde_json::to_string(progress) else {
            return;
        };
        let script =
            format!("window.__frameYouTubeProgress && window.__frameYouTubeProgress({json});");
        let _ = self.webview.evaluate_script(&script);
    }

    fn push_youtube_done(&self, outcome: &YouTubeDownloadOutcome) {
        let (ok, error) = match &outcome.result {
            Ok(_) => (true, None),
            Err(err) => (false, Some(err.as_str())),
        };
        let payload = serde_json::json!({
            "ok": ok,
            "videoId": outcome.video_id,
            "title": outcome.title,
            "audioFallbackUsed": outcome.audio_fallback_used,
            "error": error,
        });
        let Ok(json) = serde_json::to_string(&payload) else {
            return;
        };
        let script = format!("window.__frameYouTubeDone && window.__frameYouTubeDone({json});");
        let _ = self.webview.evaluate_script(&script);
    }
}

struct ExternalDownloadOutcome {
    id: String,
    title: String,
    result: Result<PathBuf, String>,
}

/// Looks at every wallpaper in `paths` on a thread of its own and sends what `look` says about it.
fn look_into<T: Send + 'static>(
    paths: Vec<String>,
    tx: Sender<Vec<(String, T)>>,
    look: fn(&std::path::Path) -> T,
) {
    std::thread::spawn(move || {
        // In parts, so that a large library on a slow disk fills in step by step.
        for part in paths.chunks(64) {
            let found = frame_scene::parallel_map(part, |path| (path.clone(), look(path.as_ref())));
            if tx.send(found).is_err() {
                return;
            }
            #[cfg(target_os = "linux")]
            crate::window::wake_main_loop();
        }
    });
}

/// Notes that `id` is being downloaded; `false` if it already is, as two downloads would write
/// the same files. The one on its way then also applies the wallpaper if `apply` asks for it.
fn start_download(running: &mut BTreeMap<String, bool>, id: &str, apply: bool) -> bool {
    if let Some(applies) = running.get_mut(id) {
        *applies |= apply;
        return false;
    }
    running.insert(id.to_string(), apply);
    true
}

enum PendingUpdate {
    Msi(PathBuf),
    #[cfg(windows)]
    Portable(crate::updater::portable::Prepared),
}

/// Top-level `frame-ui` desktop manager controller.
pub struct UiApp {
    config: UiAppConfig,
    config_path: PathBuf,
    /// Why the last save failed, until the window has shown it.
    save_error: RefCell<Option<String>>,
    settings: AppSettings,
    /// A message for the window's first state: what had to be done during startup.
    startup_toast: Option<UiToast>,
    /// When [`Self::rotate_due_displays`] next looks at the timers.
    rotation_check: Instant,
    language: Arc<RwLock<String>>,
    library: Vec<UiWallpaperItem>,
    scanned_roots: Vec<String>,
    previews: PreviewRegistry,
    supervisor: WallpaperSupervisor,
    tray: Option<SystemTrayIcon>,
    recents: Recents,
    /// The panel of the tray icon.
    #[cfg(windows)]
    tray_menu: tray_menu::TrayMenu,
    #[cfg(windows)]
    icons: crate::icons::IconAutoHider,
    hotkeys: Option<GlobalHotkeys>,
    playlist_cursors: BTreeMap<String, usize>,
    /// Start of each rotating display's running interval: its last wallpaper choice, rotation or
    /// interval change, or when it started rotating.
    playlist_last_cycles: BTreeMap<String, Instant>,
    shuffle_nonce: u64,
    shuffle_rounds: ShuffleRounds,
    session: Option<UiSession>,
    ipc_inbox: Arc<Mutex<Vec<UiRequest>>>,
    picker: picker::PickerState,
    trial: trying::TrialState,
    workshop_tx: Sender<WorkshopPageResult>,
    workshop_rx: Receiver<WorkshopPageResult>,
    sound_tx: Sender<Vec<(String, bool)>>,
    sound_rx: Receiver<Vec<(String, bool)>>,
    measured_tx: Sender<Vec<(String, Measured)>>,
    measured_rx: Receiver<Vec<(String, Measured)>>,
    steam_import: Option<favorites::SteamImport>,
    external_tx: Sender<ExternalSourcePageResult>,
    external_rx: Receiver<ExternalSourcePageResult>,
    external_dl_prog_tx: Sender<ExternalDownloadProgress>,
    external_dl_prog_rx: Receiver<ExternalDownloadProgress>,
    external_dl_tx: Sender<ExternalDownloadOutcome>,
    external_dl_rx: Receiver<ExternalDownloadOutcome>,
    /// Discover and Workshop downloads on their way by item ID, and whether to apply each one.
    active_external_downloads: BTreeMap<String, bool>,
    yt_status_tx: Sender<YouTubeToolStatus>,
    yt_status_rx: Receiver<YouTubeToolStatus>,
    yt_probe_tx: Sender<Result<YouTubePreview, String>>,
    yt_probe_rx: Receiver<Result<YouTubePreview, String>>,
    yt_dl_prog_tx: Sender<YouTubeDownloadProgress>,
    yt_dl_prog_rx: Receiver<YouTubeDownloadProgress>,
    yt_dl_tx: Sender<YouTubeDownloadOutcome>,
    yt_dl_rx: Receiver<YouTubeDownloadOutcome>,
    yt_probe_cancel: Arc<AtomicBool>,
    yt_dl_cancel: Arc<AtomicBool>,
    yt_task_active: bool,
    update_tx: Sender<UpdateCheckResult>,
    update_rx: Receiver<UpdateCheckResult>,
    update_progress_tx: Sender<UpdateDownloadProgress>,
    update_progress_rx: Receiver<UpdateDownloadProgress>,
    install_update_tx: Sender<Result<PendingUpdate, String>>,
    install_update_rx: Receiver<Result<PendingUpdate, String>>,
    update_download_in_flight: bool,
    pending_update: Option<PendingUpdate>,
    latest_update: Option<UpdateCheckResult>,
    upkeep: upkeep::Upkeep,
    #[cfg(windows)]
    widgets: widgets_tab::WidgetHost,
    we_installed: bool,
    watcher: WorkshopFolderWatcher,
    accent: WindowsAccentPalette,
    single_instance: Option<SingleInstanceGuard>,
    #[cfg(target_os = "linux")]
    setup: Option<crate::linux::setup::SetupWatcher>,
    #[cfg(target_os = "linux")]
    assignments: crate::linux::setup::AssignmentHistory,
    /// The reported failure that the extension's state explains, to reword or clear with it.
    #[cfg(target_os = "linux")]
    setup_failure: Option<String>,
    /// When to match the workers to the monitors again after they changed.
    #[cfg(target_os = "linux")]
    monitors_due: Option<Instant>,
    /// Whether the display map already shows that change while the wallpapers are paused.
    #[cfg(target_os = "linux")]
    monitors_shown: bool,
    pending_auto_resume: Option<(u8, Instant)>,
    auto_resume_retries_used: u8,
    running: bool,
    // Dropped last so STA COM remains initialized until WebView2 and Win32 windows are torn down.
    _com: ComApartmentGuard,
}

#[cfg(windows)]
fn language_from_windows_lang_id(lang_id: u16) -> &'static str {
    if matches!(lang_id, 0x0404 | 0x0c04 | 0x1404 | 0x7c04) {
        return "zh-TW";
    }
    match lang_id & 0x03ff {
        0x0004 => "zh-CN",
        0x001f => "tr",
        0x000a => "es",
        0x0016 => "pt-BR",
        0x002a => "vi",
        0x0001 => "ar",
        0x0029 => "fa",
        0x000c => "fr",
        0x0019 => "ru",
        _ => "en",
    }
}

#[cfg(target_os = "linux")]
fn detect_system_language() -> &'static str {
    language_from_locale(|name| std::env::var(name).ok())
}

/// UI language from the gettext variables: `LANGUAGE` (a priority list) unless the locale is
/// `C`, then `LC_ALL`, `LC_MESSAGES`, `LANG`.
#[cfg(target_os = "linux")]
fn language_from_locale(var: impl Fn(&str) -> Option<String>) -> &'static str {
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|name| var(name).filter(|v| !v.is_empty()))
        .unwrap_or_default();
    let preferred = var("LANGUAGE")
        .filter(|v| !v.is_empty() && locale != "C" && locale != "POSIX")
        .unwrap_or(locale);
    for entry in preferred.split(':') {
        let language = entry.to_ascii_lowercase().replace('_', "-");
        if ["zh-tw", "zh-hk", "zh-mo", "zh-hant"]
            .iter()
            .any(|tag| language.starts_with(tag))
        {
            return "zh-TW";
        }
        match entry.split(['_', '.', '@', '-']).next() {
            Some("zh") => return "zh-CN",
            Some("pt") => return "pt-BR",
            Some("vi") => return "vi",
            Some("tr") => return "tr",
            Some("fa") => return "fa",
            Some("fr") => return "fr",
            Some("ru") => return "ru",
            Some("en" | "C" | "POSIX") => return "en",
            _ => {}
        }
    }
    "en"
}

#[cfg(windows)]
fn detect_system_language() -> &'static str {
    // SAFETY: `GetUserDefaultUILanguage` reads the current user's configured UI language.
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    language_from_windows_lang_id(lang_id)
}

fn preset_label(language: &str, preset: &str) -> &'static str {
    match preset {
        "low" => tr_or(language, "preset.low", "Low"),
        "medium" => tr_or(language, "preset.medium", "Medium"),
        "high" => tr_or(language, "preset.high", "High"),
        "ultra" => tr_or(language, "preset.ultra", "Ultra"),
        _ => tr_or(language, "preset.custom", "Custom"),
    }
}

fn tray_labels_for_language(language: &str) -> TrayLabels {
    let defaults = TrayLabels::default();
    if language == "en" {
        return defaults;
    }
    TrayLabels {
        open_ui: tr_or(language, "tray.openUi", &defaults.open_ui).to_string(),
        pause: tr_or(language, "tray.pause", &defaults.pause).to_string(),
        resume: tr_or(language, "tray.resume", &defaults.resume).to_string(),
        mute: tr_or(language, "tray.mute", &defaults.mute).to_string(),
        unmute: tr_or(language, "tray.unmute", &defaults.unmute).to_string(),
        next_wallpaper: tr_or(language, "tray.nextWallpaper", &defaults.next_wallpaper).to_string(),
        next_playlist: tr_or(language, "tray.nextPlaylist", &defaults.next_playlist).to_string(),
        #[cfg(target_os = "linux")]
        previous_wallpaper: tr_or(
            language,
            "tray.previousWallpaper",
            &defaults.previous_wallpaper,
        )
        .to_string(),
        #[cfg(target_os = "linux")]
        recents: tr_or(language, "tray.recents", &defaults.recents).to_string(),
        reload: tr_or(language, "tray.reload", &defaults.reload).to_string(),
        exit: tr_or(language, "tray.exit", &defaults.exit).to_string(),
    }
}

impl UiApp {
    /// Initializes persistent settings, scans the wallpaper library, registers the system tray,
    /// and optionally opens the UI window and resumes the saved wallpaper.
    pub fn start(config: UiAppConfig) -> Result<Self, String> {
        let _ = enable_per_monitor_dpi_awareness();
        let com = ComApartmentGuard::init_sta();
        let config_path = config
            .config_path
            .clone()
            .unwrap_or_else(AppSettings::default_path);
        let (mut settings, recovered_from) = AppSettings::load_or_recover(&config_path)?;
        if settings.language == "auto" {
            settings.language = detect_system_language().to_string();
            let _ = settings.save(&config_path);
        }
        // Reconcile displayed auto-start toggle with live HKCU Run + StartupApproved state
        // (read-only unless an existing Run entry points to a deleted moved/old `.exe`).
        settings.start_with_windows = crate::autostart::reconcile_autostart_on_launch();
        crate::youtube::set_proxy(&settings.youtube_proxy);
        let previews = PreviewRegistry::default();
        // The widgets' files sit next to the settings.
        #[cfg(windows)]
        let widgets_data = {
            let data = config_path.parent().map(PathBuf::from).unwrap_or_default();
            if let Ok(mut guard) = previews.widgets_data.write() {
                *guard = Some(data.clone());
            }
            data
        };
        let language = Arc::new(RwLock::new(settings.language.clone()));
        let supervisor = WallpaperSupervisor::new();
        #[cfg(windows)]
        let icons = crate::icons::IconAutoHider::new(
            config_path.with_file_name("desktop_icons_hidden"),
            supervisor.worker_executable(),
        );
        let tray = SystemTrayIcon::new_with_ui_and_icon_and_labels(
            "frame-rust",
            Some(TRAY_LOGO_PNG),
            tray_labels_for_language(&settings.language),
        )
        .ok();
        #[cfg(windows)]
        if let Some(tray) = &tray {
            tray.set_has_panel(true);
        }
        let ipc_inbox = Arc::new(Mutex::new(Vec::new()));
        let (workshop_tx, workshop_rx) = mpsc::channel();
        let (sound_tx, sound_rx) = mpsc::channel();
        let (measured_tx, measured_rx) = mpsc::channel();
        let (external_tx, external_rx) = mpsc::channel();
        let (external_dl_prog_tx, external_dl_prog_rx) = mpsc::channel();
        let (external_dl_tx, external_dl_rx) = mpsc::channel();
        let (yt_status_tx, yt_status_rx) = mpsc::channel();
        let (yt_probe_tx, yt_probe_rx) = mpsc::channel();
        let (yt_dl_prog_tx, yt_dl_prog_rx) = mpsc::channel();
        let (yt_dl_tx, yt_dl_rx) = mpsc::channel();
        let yt_probe_cancel = Arc::new(AtomicBool::new(false));
        let yt_dl_cancel = Arc::new(AtomicBool::new(false));
        let (update_tx, update_rx) = mpsc::channel();
        let (update_progress_tx, update_progress_rx) = mpsc::channel();
        let (install_update_tx, install_update_rx) = mpsc::channel();
        let ws_dir = detect_workshop_dir(settings.we_assets_override.as_deref());
        let we_installed = ws_dir.is_some()
            || frame_scene::resolve_we_assets_dir(settings.we_assets_override.as_deref()).is_some();
        let watcher = WorkshopFolderWatcher::new(ws_dir);
        // A run that ends by itself is a test run.
        let check_updates_online = config.max_seconds.is_none();
        let accent = read_windows_accent_palette();

        let hotkeys = if settings.global_hotkeys_enabled {
            GlobalHotkeys::register_default().ok()
        } else {
            None
        };

        let shuffle_rounds = ShuffleRounds::load(config_path.with_file_name("shuffle.json"));
        let recents = Recents::load(config_path.with_file_name("recents.json"));
        let mut app = Self {
            config,
            config_path,
            save_error: RefCell::new(None),
            settings,
            startup_toast: None,
            rotation_check: Instant::now(),
            language,
            library: Vec::new(),
            scanned_roots: Vec::new(),
            previews,
            supervisor,
            tray,
            recents,
            #[cfg(windows)]
            tray_menu: tray_menu::TrayMenu::default(),
            #[cfg(windows)]
            icons,
            hotkeys,
            playlist_cursors: BTreeMap::new(),
            playlist_last_cycles: BTreeMap::new(),
            shuffle_nonce: 0,
            shuffle_rounds,
            session: None,
            ipc_inbox,
            picker: Default::default(),
            trial: Default::default(),
            workshop_tx,
            workshop_rx,
            sound_tx,
            sound_rx,
            measured_tx,
            measured_rx,
            steam_import: None,
            external_tx,
            external_rx,
            external_dl_prog_tx,
            external_dl_prog_rx,
            external_dl_tx,
            external_dl_rx,
            active_external_downloads: BTreeMap::new(),
            yt_status_tx,
            yt_status_rx,
            yt_probe_tx,
            yt_probe_rx,
            yt_dl_prog_tx,
            yt_dl_prog_rx,
            yt_dl_tx,
            yt_dl_rx,
            yt_probe_cancel,
            yt_dl_cancel,
            yt_task_active: false,
            update_tx,
            update_rx,
            update_progress_tx,
            update_progress_rx,
            install_update_tx,
            install_update_rx,
            update_download_in_flight: false,
            pending_update: None,
            latest_update: None,
            upkeep: upkeep::Upkeep::new(check_updates_online),
            #[cfg(windows)]
            widgets: widgets_tab::WidgetHost::new(widgets_data),
            we_installed,
            watcher,
            accent,
            single_instance: None,
            #[cfg(target_os = "linux")]
            setup: crate::linux::setup::SetupWatcher::start(),
            #[cfg(target_os = "linux")]
            assignments: Default::default(),
            #[cfg(target_os = "linux")]
            setup_failure: None,
            #[cfg(target_os = "linux")]
            monitors_due: None,
            #[cfg(target_os = "linux")]
            monitors_shown: false,
            pending_auto_resume: None,
            auto_resume_retries_used: 0,
            running: true,
            _com: com,
        };
        app.sync_global_hotkeys();
        app.sync_tray_playlists();

        if let Some(backup) = recovered_from {
            tracing::warn!("settings were unreadable; kept as {}", backup.display());
            let path = backup.display().to_string();
            app.startup_toast = Some(UiToast {
                kind: "error".into(),
                message: app.tr_ui_fmt(
                    "toast.settingsRecovered",
                    "Settings were damaged and have been reset. The old file is at {path}",
                    &[("path", path.as_str())],
                ),
            });
        }

        // Smoke runs skip the single-instance guard and could delete a running app's trial.
        if app.config.max_seconds.is_none() {
            app.trial.clear_leftovers();
        }
        app.rescan_library();
        trim_process_working_set();
        // Before anything is shown: the names of the displays may be others than last time.
        #[cfg(windows)]
        app.follow_display_names();
        // Chosen before the resume below, so that the old wallpaper is not loaded first.
        if app.config.auto_resume
            && app.settings.playlist_change_on_start
            && !app.settings.wallpapers_stopped
            && !app.settings.monitors.is_empty()
        {
            app.choose_next_wallpapers(&app.current_rotation_targets(), false, false);
        }
        #[cfg(target_os = "linux")]
        {
            app.assignments =
                crate::linux::setup::AssignmentHistory::new(app.settings.monitors.clone());
        }

        #[cfg(target_os = "linux")]
        crate::linux::monitors::watch();

        if app.config.auto_resume {
            let had_assignments = !app.settings.monitors.is_empty();
            let resumed_ok = app.try_auto_resume();
            tracing::info!(
                start_minimized = app.config.start_minimized,
                had_assignments,
                resumed_ok,
                tray_ready = app.tray.is_some(),
                portable = is_portable_install(),
                "frame-rust startup completed"
            );
            if had_assignments && !resumed_ok {
                app.pending_auto_resume = Some((1, Instant::now() + Duration::from_millis(2000)));
            }
        }

        app.sync_tray_tooltip();

        if !app.config.start_minimized {
            app.open_or_focus_window()?;
        }

        Ok(app)
    }

    fn tr_ui(&self, key: &str, fallback: &str) -> String {
        tr_or(&self.settings.language, key, fallback).to_string()
    }

    fn tr_ui_fmt(&self, key: &str, fallback: &str, args: &[(&str, &str)]) -> String {
        tr_fmt(&self.settings.language, key, fallback, args)
    }

    fn sync_tray_language(&mut self) {
        if let Some(ref mut tray) = self.tray {
            tray.set_labels(tray_labels_for_language(&self.settings.language));
        }
    }

    /// Runs the main Win32 + tray + IPC event loop until the user chooses Exit from the tray
    /// (or `max_seconds` expires in smoke-test mode).
    pub fn run(mut self) -> Result<(), String> {
        // The instance guard is attached after start(). If neither relaunch nor
        // a panel can restore a minimized launch, don't leave the UI unreachable.
        #[cfg(target_os = "linux")]
        if self.config.start_minimized
            && self.config.max_seconds.is_none()
            && self.single_instance.is_none()
            && !self.tray.as_ref().is_some_and(SystemTrayIcon::has_host)
        {
            tracing::warn!("no tray host or activation socket; opening the window");
            self.open_or_focus_window()?;
        }

        let started = Instant::now();
        let mut last_telemetry = Instant::now();
        let mut last_workshop_watch = Instant::now();
        #[cfg(windows)]
        let mut displays = displays::DisplayChanges::default();

        while self.running {
            if let Some(limit) = self.config.max_seconds
                && started.elapsed() >= Duration::from_secs(limit)
            {
                break;
            }

            // 1. Pump UI window messages, reconcile minimize/restore/resize/Snap cleanly, or close-to-tray.
            if let Some(ref mut session) = self.session {
                session.window.pump_messages();
                session.reconcile_window_state();
                session.flush_drag_indicator();
                if session.window.take_close_requested() {
                    #[cfg(windows)]
                    let tray_reachable = self.tray.is_some();
                    // Query the panel at most once. A second launch can restore the
                    // window even if registering the tray icon itself failed.
                    #[cfg(target_os = "linux")]
                    let has_host = self.settings.close_to_tray
                        && self.tray.as_ref().is_some_and(SystemTrayIcon::has_host);
                    #[cfg(target_os = "linux")]
                    let tray_reachable = has_host || self.single_instance.is_some();
                    if self.settings.close_to_tray && tray_reachable {
                        #[cfg(target_os = "linux")]
                        if !has_host {
                            tracing::info!("no tray host; launch frame-rust again to reopen");
                            crate::linux::notify::show_close_hint_once(
                                self.tr_ui("notify.stillRunningTitle", "frame-rust is still running"),
                                self.tr_ui(
                                    "notify.stillRunningBody",
                                    "Open frame-rust again to show the window. To quit, use Settings, Quit frame-rust.",
                                ),
                            );
                        }
                        tracing::info!("closing UI window to system tray (0 MB UI RAM)");
                        self.session = None;
                        trim_process_working_set();
                    } else {
                        tracing::info!("window closed without minimizing to tray; exiting");
                        self.running = false;
                    }
                }
            } else {
                // Keep draining thread messages while closed to tray so stale Win32 messages
                // never mask or starve `SingleInstanceGuard`'s duplicate-launch wake event.
                pump_thread_messages();
            }

            // 2. Drain IPC messages from WebView2.
            let pending_ipc: Vec<UiRequest> = self
                .ipc_inbox
                .lock()
                .map(|mut g| std::mem::take(&mut *g))
                .unwrap_or_default();
            for req in pending_ipc {
                self.handle_ipc(req);
            }
            self.poll_picker();

            // 3. Poll system tray menu commands and global hotkeys.
            let tray_cmds = self
                .tray
                .as_mut()
                .map(SystemTrayIcon::poll_commands)
                .unwrap_or_default();
            for cmd in tray_cmds {
                self.handle_tray(cmd);
            }
            #[cfg(windows)]
            self.tend_tray_panel();
            let hotkey_acts = self
                .hotkeys
                .as_mut()
                .map(GlobalHotkeys::poll_actions)
                .unwrap_or_default();
            for act in hotkey_acts {
                match act {
                    HotkeyAction::TogglePause => self.handle_tray(TrayCommand::TogglePause),
                    HotkeyAction::ToggleMute => self.handle_tray(TrayCommand::ToggleMute),
                    HotkeyAction::NextWallpaper => self.handle_tray(TrayCommand::NextWallpaper),
                    #[cfg(target_os = "linux")]
                    HotkeyAction::PreviousWallpaper => self.open_previous(),
                    // The worker rewinds its own player, so nothing on screen blinks (#94).
                    #[cfg(windows)]
                    HotkeyAction::Replay => self.supervisor.replay(),
                    #[cfg(windows)]
                    HotkeyAction::Custom(at) => self.run_shortcut(at),
                }
            }
            // A no to the desktop's shortcut question turns the setting off, which keeps the answer.
            #[cfg(target_os = "linux")]
            if self
                .hotkeys
                .as_mut()
                .is_some_and(GlobalHotkeys::take_refusal)
            {
                self.hotkeys = None;
                self.settings.global_hotkeys_enabled = false;
                self.save_settings();
                self.push_state_to_ui(None);
            }

            // 4. Drain completed background Steam Workshop, external free sources, update check, and MSI download results.
            while let Ok(page_res) = self.workshop_rx.try_recv() {
                if let Some(ref err) = page_res.error {
                    tracing::warn!("steam workshop fetch failed: {err}");
                }
                if let Some(ref session) = self.session {
                    session.push_workshop_page(&page_res);
                }
            }
            while let Ok(found) = self.sound_rx.try_recv() {
                if let Some(ref session) = self.session {
                    session.push_sound(&found);
                }
            }
            while let Ok(found) = self.measured_rx.try_recv() {
                if let Some(ref session) = self.session {
                    session.push_measured(&found);
                }
            }
            self.tick_steam_import();
            while let Ok(ext_res) = self.external_rx.try_recv() {
                if let Some(ref err) = ext_res.error {
                    tracing::warn!("external source `{}` failed: {err}", ext_res.source);
                }
                if let Some(ref session) = self.session {
                    session.push_external_page(&ext_res);
                }
            }
            let mut latest_ext_prog: std::collections::HashMap<String, ExternalDownloadProgress> =
                std::collections::HashMap::new();
            while let Ok(p) = self.external_dl_prog_rx.try_recv() {
                latest_ext_prog.insert(p.id.clone(), p);
            }
            if !latest_ext_prog.is_empty()
                && let Some(ref session) = self.session
            {
                for prog in latest_ext_prog.values() {
                    session.push_external_download_progress(prog);
                }
            }
            self.tick_trial();
            while let Ok(outcome) = self.external_dl_rx.try_recv() {
                let apply = self
                    .active_external_downloads
                    .remove(&outcome.id)
                    .unwrap_or(false);
                let (ok, toast) = match outcome.result {
                    Ok(dir) => {
                        self.rescan_library();
                        // Already announced here, so the folder watcher must not repeat it.
                        let _ = self.watcher.poll_changes();
                        let toast = if apply {
                            let target_mon = self.settings.resolved_default_monitor().to_string();
                            self.yield_trial(&target_mon);
                            self.restart_rotation(&target_mon);
                            self.assign_wallpaper(&target_mon, dir.clone());
                            self.save_settings();
                            match self.supervisor.apply_on_monitor(
                                &target_mon,
                                dir,
                                Some(outcome.title.clone()),
                                &self.settings,
                            ) {
                                Ok(()) => {
                                    self.sync_tray_tooltip();
                                    UiToast {
                                        kind: "ok".into(),
                                        message: self.tr_ui_fmt(
                                            "toast.downloadedApplied",
                                            "Downloaded & applied {title}",
                                            &[("title", outcome.title.as_str())],
                                        ),
                                    }
                                }
                                Err(err) => UiToast {
                                    kind: "error".into(),
                                    message: self.tr_ui_fmt(
                                        "toast.downloadedLaunchFailed",
                                        "Downloaded {title}, launch failed: {error}",
                                        &[
                                            ("title", outcome.title.as_str()),
                                            ("error", err.as_str()),
                                        ],
                                    ),
                                },
                            }
                        } else {
                            UiToast {
                                kind: "ok".into(),
                                message: self.tr_ui_fmt(
                                    "toast.downloadedInstalled",
                                    "Downloaded {title} into Installed",
                                    &[("title", outcome.title.as_str())],
                                ),
                            }
                        };
                        (true, toast)
                    }
                    Err(err) => {
                        tracing::warn!(
                            "external wallpaper download `{}` failed: {err}",
                            outcome.id
                        );
                        (
                            false,
                            UiToast {
                                kind: "error".into(),
                                message: err,
                            },
                        )
                    }
                };
                if let Some(ref session) = self.session {
                    session.push_external_download_done(&outcome.id, ok);
                }
                self.push_state_to_ui(Some(toast));
            }
            while let Ok(yt_status) = self.yt_status_rx.try_recv() {
                if let Some(ref session) = self.session {
                    session.push_youtube_status(&yt_status);
                }
            }
            while let Ok(yt_preview) = self.yt_probe_rx.try_recv() {
                if let Some(ref session) = self.session {
                    session.push_youtube_preview(&yt_preview);
                }
            }
            let mut latest_yt_prog: Option<YouTubeDownloadProgress> = None;
            while let Ok(p) = self.yt_dl_prog_rx.try_recv() {
                latest_yt_prog = Some(p);
            }
            if let Some(ref prog) = latest_yt_prog
                && let Some(ref session) = self.session
            {
                session.push_youtube_progress(prog);
            }
            while let Ok(outcome) = self.yt_dl_rx.try_recv() {
                self.yt_task_active = false;
                let toast = match &outcome.result {
                    Ok(dir) => {
                        self.rescan_library();
                        let fb_note = if outcome.audio_fallback_used {
                            self.tr_ui(
                                "yt.toast.audioFallbackNote",
                                " (pre-muxed audio — install ffmpeg for HD audio)",
                            )
                        } else {
                            String::new()
                        };
                        if outcome.apply {
                            let target_mon = self.settings.resolved_default_monitor().to_string();
                            self.yield_trial(&target_mon);
                            self.restart_rotation(&target_mon);
                            self.assign_wallpaper(&target_mon, dir.clone());
                            self.save_settings();
                            match self.supervisor.apply_on_monitor(
                                &target_mon,
                                dir.clone(),
                                Some(outcome.title.clone()),
                                &self.settings,
                            ) {
                                Ok(()) => {
                                    self.sync_tray_tooltip();
                                    UiToast {
                                        kind: "ok".into(),
                                        message: self.tr_ui_fmt(
                                            "yt.toast.importedApplied",
                                            "Imported & applied {title}{note}",
                                            &[
                                                ("title", outcome.title.as_str()),
                                                ("note", fb_note.as_str()),
                                            ],
                                        ),
                                    }
                                }
                                Err(err) => UiToast {
                                    kind: "error".into(),
                                    message: self.tr_ui_fmt(
                                        "yt.toast.importedLaunchFailed",
                                        "Imported {title}, launch failed: {error}",
                                        &[
                                            ("title", outcome.title.as_str()),
                                            ("error", err.as_str()),
                                        ],
                                    ),
                                },
                            }
                        } else {
                            UiToast {
                                kind: "ok".into(),
                                message: self.tr_ui_fmt(
                                    "yt.toast.importedInstalled",
                                    "Imported {title} into Installed{note}",
                                    &[
                                        ("title", outcome.title.as_str()),
                                        ("note", fb_note.as_str()),
                                    ],
                                ),
                            }
                        }
                    }
                    Err(err) => {
                        tracing::warn!("youtube import `{}` failed: {err}", outcome.video_id);
                        UiToast {
                            kind: if err.to_ascii_lowercase().contains("cancelled") {
                                "info".into()
                            } else {
                                "error".into()
                            },
                            message: err.clone(),
                        }
                    }
                };
                if let Some(ref session) = self.session {
                    session.push_youtube_done(&outcome);
                }
                self.push_state_to_ui(Some(toast));
            }
            while let Ok(upd) = self.update_rx.try_recv() {
                self.receive_update_check(upd);
            }
            self.tick_upkeep();
            #[cfg(windows)]
            self.keep_widgets_running();
            let mut latest_prog: Option<UpdateDownloadProgress> = None;
            while let Ok(p) = self.update_progress_rx.try_recv() {
                latest_prog = Some(p);
            }
            if let Some(prog) = latest_prog
                && let Some(ref session) = self.session
            {
                session.push_update_progress(&prog);
            }
            while let Ok(dl_res) = self.install_update_rx.try_recv() {
                self.update_download_in_flight = false;
                match dl_res {
                    Ok(update) => {
                        tracing::info!("update verified; shutting down frame-rust for upgrade");
                        self.pending_update = Some(update);
                        self.running = false;
                        break;
                    }
                    Err(err) => {
                        self.push_state_to_ui(Some(UiToast {
                            kind: "error".into(),
                            message: err,
                        }));
                    }
                }
            }
            if !self.running {
                break;
            }

            // 5. Watch Steam Workshop subscription, download, and content folders for automatic live import.
            let watch_interval = if self.session.is_some() {
                Duration::from_secs(3)
            } else {
                Duration::from_secs(10)
            };
            if last_workshop_watch.elapsed() >= watch_interval {
                last_workshop_watch = Instant::now();
                let we_assets = self.settings.we_assets_override.as_deref();
                self.watcher
                    .attach_if_missing(|| detect_workshop_dir(we_assets));
                let newly_sub = self.watcher.poll_newly_subscribed();
                if !newly_sub.is_empty() && self.session.is_some() {
                    let id = newly_sub[0].clone();
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui_fmt(
                            "toast.steamSubscriptionDetected",
                            "Steam subscription {id} detected — if Steam paused the download, start it in Steam Downloads",
                            &[("id", id.as_str())],
                        ),
                    }));
                }
                let started_dl = self.watcher.poll_downloading();
                if !started_dl.is_empty() && self.session.is_some() {
                    let id = started_dl[0].clone();
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui_fmt(
                            "toast.steamDownloading",
                            "Steam is downloading Workshop item {id} — it will appear in Installed automatically",
                            &[("id", id.as_str())],
                        ),
                    }));
                }
                if let Some(added_ids) = self.watcher.poll_changes() {
                    self.rescan_library();
                    let msg = if added_ids.len() == 1 {
                        let id = &added_ids[0];
                        let title = self
                            .library
                            .iter()
                            .find(|w| w.id == *id)
                            .map(|w| w.title.as_str())
                            .unwrap_or(id.as_str());
                        self.tr_ui_fmt(
                            "toast.workshopReadyTitle",
                            "Workshop wallpaper ready: {title}",
                            &[("title", title)],
                        )
                    } else if !added_ids.is_empty() {
                        let count = added_ids.len().to_string();
                        self.tr_ui_fmt(
                            "toast.workshopReadyCount",
                            "{count} new Workshop wallpapers ready",
                            &[("count", count.as_str())],
                        )
                    } else {
                        self.tr_ui("toast.workshopUpdated", "Steam Workshop library updated")
                    };
                    self.push_state_to_ui(Some(UiToast {
                        kind: "ok".into(),
                        message: msg,
                    }));
                }
            }

            // 6. Automatic per-display / global Playlist rotation when enabled in Settings (#78).
            if !self.supervisor.is_paused() && !self.trying() {
                self.rotate_due_displays();
            }

            #[cfg(target_os = "linux")]
            self.follow_setup();
            #[cfg(target_os = "linux")]
            self.follow_monitors();

            // 7. Poll background wallpaper worker liveness + periodic RAM telemetry while visible.
            // While trying, `tick_trial` polls: a failure there goes back instead of
            // rolling back the saved assignments.
            if !self.trial_playing() && self.supervisor.poll() {
                self.sync_tray_tooltip();
                let ready_titles = self.supervisor.take_ready_titles();
                let status = self.supervisor.status(&self.settings);
                // A failed change or a missing extension is reported at once, not retried.
                #[cfg(target_os = "linux")]
                let retry = !self.handle_failed_worker(status.last_error.is_some());
                #[cfg(windows)]
                let retry = true;
                // If an auto-resumed worker fails right after Windows logon (e.g. Explorer
                // `Progman` not ready yet or transient WebView2 lock), schedule a quiet retry.
                if retry
                    && !self.trying()
                    && status.last_error.is_some()
                    && self.config.auto_resume
                    && !self.settings.monitors.is_empty()
                    && started.elapsed() < Duration::from_secs(90)
                    && self.pending_auto_resume.is_none()
                    && self.auto_resume_retries_used < 8
                    && status.worker_count == 0
                {
                    self.auto_resume_retries_used += 1;
                    let attempt = self.auto_resume_retries_used;
                    let delay_ms = match attempt {
                        1 => 2000,
                        2 => 4000,
                        3 => 6000,
                        _ => 10_000,
                    };
                    tracing::info!(
                        attempt,
                        delay_ms,
                        "scheduling startup auto-resume retry after early worker exit"
                    );
                    self.pending_auto_resume =
                        Some((attempt, Instant::now() + Duration::from_millis(delay_ms)));
                } else if let Some(msg) = status.last_error {
                    let err_toast = Some(UiToast {
                        kind: "error".into(),
                        message: self.tr_ui_fmt(
                            "toast.wallpaperFailed",
                            "Wallpaper failed: {error}",
                            &[("error", msg.as_str())],
                        ),
                    });
                    #[cfg(target_os = "linux")]
                    let err_toast = self.explain_setup_failure().or(err_toast);
                    self.push_state_to_ui(err_toast);
                } else if !ready_titles.is_empty() {
                    let joined = ready_titles.join(", ");
                    self.push_state_to_ui(Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui_fmt(
                            "toast.applied",
                            "Applied {title}",
                            &[("title", joined.as_str())],
                        ),
                    }));
                } else {
                    self.push_state_to_ui(None);
                }
            } else if let Some((attempt, due)) = self.pending_auto_resume
                && !self.trying()
                && Instant::now() >= due
            {
                if self.supervisor.status(&self.settings).worker_count > 0 {
                    self.pending_auto_resume = None;
                } else if self.try_auto_resume() {
                    tracing::info!(attempt, "startup auto-resume succeeded on retry");
                    self.pending_auto_resume = None;
                    self.sync_tray_tooltip();
                    self.push_state_to_ui(None);
                } else if attempt < 8 {
                    self.auto_resume_retries_used = attempt + 1;
                    let delay_ms = match attempt {
                        1 => 3000,
                        2 => 5000,
                        3 => 8000,
                        _ => 10_000,
                    };
                    self.pending_auto_resume = Some((
                        attempt + 1,
                        Instant::now() + Duration::from_millis(delay_ms),
                    ));
                } else {
                    self.pending_auto_resume = None;
                }
            } else if last_telemetry.elapsed()
                >= if self.supervisor.has_stream_telemetry() {
                    Duration::from_secs(1)
                } else {
                    Duration::from_secs(2)
                }
            {
                last_telemetry = Instant::now();
                if let Some(ref session) = self.session
                    && session.webview_visible
                    && !session.window.is_minimized()
                {
                    let status = self.supervisor.status(&self.settings);
                    session.push_status_only(&status);
                }
            }

            // Poll worker exits before restoring a display that just returned.
            #[cfg(windows)]
            self.follow_windows_displays(&mut displays);

            // Event-driven Win32 wait: 0 ms latency for input/resize/minimize and duplicate-launch
            // single-instance activation, with near-0% idle CPU. Poll faster briefly during overlap
            // wallpaper hotswaps so the retiring worker exits within ~25 ms of frame 1.
            let timeout_ms =
                if self.supervisor.has_retiring() || self.supervisor.has_pending_ready() {
                    25
                } else if !self.active_external_downloads.is_empty()
                    || self.yt_task_active
                    || self.trial_downloading()
                    || self.picker.is_scanning()
                {
                    50
                } else if self.session.is_none() && self.pending_auto_resume.is_none() {
                    1000
                } else {
                    250
                };
            // Look again soon while the icons are hidden, so they come back at once.
            #[cfg(windows)]
            let timeout_ms = {
                let minutes = self.settings.hide_desktop_icons_minutes;
                let after =
                    (minutes > 0).then(|| Duration::from_secs(u64::from(minutes.min(1440)) * 60));
                if self.icons.tick(after, self.settings.hide_taskbar_when_idle) {
                    timeout_ms.min(100)
                } else {
                    timeout_ms
                }
            };
            // The numbers in the panel are fresh every second.
            #[cfg(windows)]
            let timeout_ms = if self.tray_menu.is_open() {
                timeout_ms.min(250)
            } else {
                timeout_ms
            };
            let wake_handle = self
                .single_instance
                .as_ref()
                .map(SingleInstanceGuard::activate_event);
            if wait_for_ui_messages_or_event(timeout_ms, wake_handle) {
                tracing::info!("duplicate frame-rust launch detected; restoring existing window");
                if let Err(err) = self.open_or_focus_window() {
                    tracing::error!("failed to restore UI window on activation: {err}");
                }
            }
        }

        // Without this line a log cannot tell a normal exit from the process being killed.
        tracing::info!("event loop ended; shutting down");

        // Strict teardown order: cancel external subprocesses -> destroy WebView2 UI ->
        // unregister hotkeys -> remove tray -> stop workers -> release single-instance mutex.
        self.yt_probe_cancel.store(true, Ordering::Release);
        self.yt_dl_cancel.store(true, Ordering::Release);
        self.session = None;
        self.hotkeys = None;
        self.tray = None;
        #[cfg(windows)]
        self.icons.show();
        self.drop_trial();
        self.supervisor.stop();
        self.delete_doomed();
        self.single_instance = None;

        // Apply a staged ZIP or launch the MSI helper only after workers, UI handles
        // and the instance mutex have been released.
        if let Some(update) = self.pending_update.take() {
            #[cfg(windows)]
            let msi_path = match update {
                PendingUpdate::Msi(path) => path,
                PendingUpdate::Portable(package) => return package.install(&self.config),
            };
            #[cfg(not(windows))]
            let PendingUpdate::Msi(msi_path) = update;
            let current_exe = std::env::current_exe().ok();
            if let Err(err) =
                launch_detached_msi_upgrade(&msi_path, std::process::id(), current_exe.as_deref())
            {
                tracing::error!(error = %err, "failed to launch detached MSI updater");
                return Err(err);
            }
        }
        Ok(())
    }

    /// Applies the wallpaper that was waiting for the extension and updates the notice.
    #[cfg(target_os = "linux")]
    fn follow_setup(&mut self) {
        if crate::window::take_accent_update() {
            self.accent = read_windows_accent_palette();
            self.push_state_to_ui(None);
        }
        self.assignments.observe(&self.settings.monitors);
        let Some(notice) = self.setup.as_ref().and_then(|s| s.take_change()) else {
            return;
        };
        use crate::linux::setup::SetupState;
        let reworded = self.reword_setup_failure(notice.state);
        // Without the extension a running wallpaper is an ordinary fullscreen window covering
        // the desktop, so stop it until the extension is back.
        let unloaded = matches!(
            notice.state,
            SetupState::Disabled
                | SetupState::AllDisabled
                | SetupState::Unsupported
                | SetupState::Error
        );
        if unloaded {
            // Going back first, so that the assignment to resume later is the saved one.
            self.end_trial();
        }
        if unloaded && self.supervisor.status(&self.settings).worker_count > 0 {
            self.supervisor.stop();
            self.assignments.waiting = true;
            self.sync_tray_tooltip();
            self.push_state_to_ui(None);
        } else if notice.state.shows_wallpapers() && std::mem::take(&mut self.assignments.waiting) {
            self.try_auto_resume();
            self.sync_tray_tooltip();
            self.push_state_to_ui(None);
        } else if reworded {
            self.push_state_to_ui(None);
        } else if let Some(session) = &self.session {
            session.push_setup(notice);
        }
    }

    /// What to tell the user about the extension in `state`, if it is the reason for a failure.
    #[cfg(target_os = "linux")]
    fn setup_failure_message(&self, state: crate::linux::setup::SetupState) -> Option<String> {
        crate::linux::setup::failure_text(state).map(|(key, text)| self.tr_ui(key, text))
    }

    /// Replaces a worker's extension error with the actual state and the next step, in the
    /// status and in the returned toast.
    #[cfg(target_os = "linux")]
    fn explain_setup_failure(&mut self) -> Option<UiToast> {
        let error = self.supervisor.last_error()?;
        let from_extension = error
            .contains(&frame_desktop_host::DesktopHostError::GnomeExtensionMissing.to_string())
            || self.setup_failure.as_deref() == Some(error);
        if !from_extension {
            return None;
        }
        let message = self.setup_failure_message(self.setup.as_ref()?.notice().state)?;
        self.supervisor.set_last_error(Some(message.clone()));
        self.setup_failure = Some(message.clone());
        // The page removes a "setup" toast as soon as the extension's state moves on.
        Some(UiToast {
            kind: "setup".into(),
            message: self.tr_ui_fmt(
                "toast.wallpaperFailed",
                "Wallpaper failed: {error}",
                &[("error", message.as_str())],
            ),
        })
    }

    /// Keeps an explained failure true for the new `state`, and removes it once the extension
    /// is ready. Returns `true` if the status changed.
    #[cfg(target_os = "linux")]
    fn reword_setup_failure(&mut self, state: crate::linux::setup::SetupState) -> bool {
        let Some(shown) = self.setup_failure.take() else {
            return false;
        };
        if self.supervisor.last_error() != Some(shown.as_str()) {
            return false;
        }
        self.setup_failure = self.setup_failure_message(state);
        self.supervisor.set_last_error(self.setup_failure.clone());
        true
    }

    /// Keeps the assignment when the extension is the problem, and otherwise restores the one
    /// from before a change that failed. Returns `true` if the failure was handled.
    #[cfg(target_os = "linux")]
    fn handle_failed_worker(&mut self, failed: bool) -> bool {
        if !failed {
            return false;
        }
        if self
            .setup
            .as_ref()
            .is_some_and(|s| !s.notice().state.shows_wallpapers())
        {
            self.assignments.waiting = true;
            return true;
        }
        if !self.assignments.recently_changed() {
            return false;
        }
        self.settings.monitors = self.assignments.roll_back();
        self.supervisor.forget_exited();
        if let Err(err) = self.settings.save(&self.config_path) {
            tracing::warn!("could not restore the previous wallpaper assignment: {err}");
        }
        true
    }

    /// Starts the wallpapers of monitors that were plugged in and stops those of monitors that
    /// are gone, without changing the saved assignments.
    #[cfg(target_os = "linux")]
    fn follow_monitors(&mut self) {
        use crate::linux::monitors::SharedWorker;

        if crate::linux::monitors::take_change() {
            // The outputs settle shortly after the signal.
            self.monitors_due = Some(Instant::now() + Duration::from_millis(500));
            self.monitors_shown = false;
        }
        if self.monitors_due.is_none_or(|due| Instant::now() < due) {
            return;
        }
        if self.supervisor.is_paused() {
            // The workers follow after the pause; the display map updates now.
            if !std::mem::replace(&mut self.monitors_shown, true) {
                self.push_state_to_ui(None);
            }
            return;
        }
        self.monitors_due = None;
        if self.supervisor.worker_keys().is_some()
            && !self.assignments.waiting
            && !self.settings.wallpapers_stopped
        {
            let connected = connected_monitors();
            let mut desired = crate::linux::monitors::desired_workers(
                &self.settings.worker_assignments(&connected),
                self.settings.resolved_default_monitor(),
                &connected,
            );
            if let Some(shared) = self.supervisor.shared_wallpaper()
                && !desired.is_empty()
            {
                match crate::linux::monitors::plan_shared_worker(shared, &desired, &connected) {
                    SharedWorker::Keep => {
                        desired = BTreeMap::from([("default".to_string(), shared.to_path_buf())]);
                    }
                    SharedWorker::StopFirst => self.supervisor.stop_monitor("default"),
                    SharedWorker::Split => {}
                }
            }
            let running = self.supervisor.worker_keys().unwrap_or_default();
            for (key, path) in desired.iter().filter(|(k, _)| !running.contains(k)) {
                let title = self.find_title_for_path(path);
                if let Err(err) =
                    self.supervisor
                        .apply_on_monitor(key, path.clone(), title, &self.settings)
                {
                    tracing::warn!("could not start the wallpaper on {key}: {err}");
                }
            }
            for key in self.supervisor.worker_keys().unwrap_or_default() {
                if !desired.contains_key(&key) {
                    self.supervisor.stop_monitor(&key);
                }
            }
            self.supervisor
                .restore_audio_with_monitors(&self.settings, &connected);
            self.sync_tray_tooltip();
        }
        self.push_state_to_ui(None);
    }

    fn try_auto_resume(&mut self) -> bool {
        if self.settings.wallpapers_stopped {
            return true;
        }
        let connected = connected_monitors();
        let assignments = self.settings.worker_assignments(&connected);
        if assignments.is_empty() {
            return false;
        }
        let mut all_ok = true;
        if let Some(default_path) = assignments.get("default") {
            let title = self.find_title_for_path(default_path);
            if let Err(err) = self.supervisor.apply_on_monitor(
                "default",
                default_path.clone(),
                title,
                &self.settings,
            ) {
                tracing::warn!("auto-resume skipped: {err}");
                all_ok = false;
            }
        } else {
            for (mon_key, wp_path) in assignments {
                #[cfg(windows)]
                if !connected.contains(&mon_key) {
                    // Keep the assignment for the next WM_DISPLAYCHANGE.
                    if connected.is_empty() {
                        all_ok = false;
                    }
                    continue;
                }
                let title = self.find_title_for_path(&wp_path);
                if let Err(err) =
                    self.supervisor
                        .apply_on_monitor(&mon_key, wp_path, title, &self.settings)
                {
                    tracing::warn!("auto-resume on {mon_key} skipped: {err}");
                    all_ok = false;
                }
            }
        }
        all_ok
    }

    /// Attaches a [`SingleInstanceGuard`] so duplicate launches wake and restore this window.
    pub fn with_single_instance(mut self, guard: SingleInstanceGuard) -> Self {
        self.single_instance = Some(guard);
        self
    }

    fn open_or_focus_window(&mut self) -> Result<(), String> {
        if let Some(ref session) = self.session {
            session.window.focus();
            return Ok(());
        }
        let session = UiSession::open(
            self.previews.clone(),
            Arc::clone(&self.language),
            Arc::clone(&self.ipc_inbox),
            self.config.devtools,
        )?;
        self.session = Some(session);
        Ok(())
    }

    fn rescan_library(&mut self) {
        self.we_installed =
            frame_scene::resolve_we_assets_dir(self.settings.we_assets_override.as_deref())
                .is_some();
        let scan = scan_wallpaper_library(
            &self.settings.extra_library_dirs,
            self.settings.we_assets_override.as_deref(),
        );
        self.scanned_roots = scan
            .scanned_roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let (items, preview_map) = build_library_items(&scan, &self.settings);
        self.previews.replace_all(preview_map);
        self.library = items;
        #[cfg(target_os = "linux")]
        self.sync_tray_recents();
    }

    /// Adds the folders and screen playlists of Wallpaper Engine to the ones here, and says what
    /// came of it.
    fn import_wallpaper_engine(&mut self) -> UiToast {
        let toast = |kind: &str, message: String| UiToast {
            kind: kind.into(),
            message,
        };
        let config =
            frame_scene::resolve_we_assets_dir(self.settings.we_assets_override.as_deref())
                .and_then(|assets| Some(assets.parent()?.join("config.json")));
        let Some(config) = config.filter(|path| path.is_file()) else {
            return toast(
                "error",
                self.tr_ui(
                    "toast.weImportNotFound",
                    "Wallpaper Engine's settings were not found",
                ),
            );
        };
        let user = std::env::var("USERNAME").ok();
        let lists = std::fs::read_to_string(&config)
            .map_err(|err| err.to_string())
            .and_then(|text| read_lists(&text, user.as_deref()));
        let lists = match lists {
            Ok(lists) => lists,
            Err(error) => {
                tracing::warn!(file = %config.display(), %error, "Wallpaper Engine import failed");
                return toast(
                    "error",
                    self.tr_ui_fmt(
                        "toast.weImportUnreadable",
                        "Could not read Wallpaper Engine's settings: {error}",
                        &[("error", error.as_str())],
                    ),
                );
            }
        };
        if lists.folders.is_empty() && lists.playlists.is_empty() {
            return toast(
                "info",
                self.tr_ui(
                    "toast.weImportNothing",
                    "Wallpaper Engine has no folders or playlists to import",
                ),
            );
        }
        // Wallpapers that arrived since the last look count too.
        self.rescan_library();
        let library: Vec<Known<'_>> = self
            .library
            .iter()
            .map(|w| Known {
                id: &w.id,
                key: &w.norm_key,
            })
            .collect();
        let folders = merge(&mut self.settings.library_folders, &lists.folders, &library);
        let playlists = merge(&mut self.settings.playlists, &lists.playlists, &library);
        self.settings.sanitize();
        self.save_settings();
        let (folder_count, playlist_count) =
            (folders.lists.to_string(), playlists.lists.to_string());
        let mut message = self.tr_ui_fmt(
            "toast.weImported",
            "Imported from Wallpaper Engine. Folders: {folders}, playlists: {playlists}",
            &[
                ("folders", folder_count.as_str()),
                ("playlists", playlist_count.as_str()),
            ],
        );
        let missing = folders.missing + playlists.missing;
        if missing > 0 {
            let missing = missing.to_string();
            message.push_str(". ");
            message.push_str(&self.tr_ui_fmt(
                "toast.weImportMissing",
                "Entries whose wallpaper is not in your library: {count}",
                &[("count", missing.as_str())],
            ));
        }
        toast("ok", message)
    }

    fn find_title_for_path(&self, path: &std::path::Path) -> Option<String> {
        let key = normalize_wallpaper_key(path);
        self.library
            .iter()
            .find(|w| w.norm_key == key)
            .map(|w| w.title.clone())
    }

    fn sync_tray_tooltip(&mut self) {
        let paused = self.supervisor.is_paused();
        let muted = self.settings.muted;
        let language = self.settings.language.clone();
        let tip = match self.supervisor.active_path() {
            Some(p) => {
                let title = self.find_title_for_path(p).unwrap_or_else(|| {
                    tr_or(&language, "status.activeWallpaper", "Active Wallpaper").to_string()
                });
                if paused {
                    tr_fmt(
                        &language,
                        "tray.tooltipPaused",
                        "frame-rust — {title} (Paused)",
                        &[("title", title.as_str())],
                    )
                } else {
                    tr_fmt(
                        &language,
                        "tray.tooltip",
                        "frame-rust — {title}",
                        &[("title", title.as_str())],
                    )
                }
            }
            None => tr_or(
                &language,
                "tray.tooltipDefault",
                "frame-rust — Live Wallpaper Engine",
            )
            .to_string(),
        };
        if let Some(ref mut tray) = self.tray {
            tray.update_status(paused, muted, &tip);
        }
        self.note_recent();
        #[cfg(target_os = "linux")]
        self.sync_tray_recents();
    }

    /// Saves the settings; the next [`Self::push_state_to_ui`] says so if that failed.
    fn save_settings(&self) {
        if let Err(err) = self.settings.save(&self.config_path) {
            tracing::error!("{err}");
            self.save_error.replace(Some(err));
        }
        self.sync_tray_playlists();
    }

    fn set_wallpaper_music(&mut self, wallpaper: &std::path::Path, music: Option<PathBuf>) {
        self.settings.set_wallpaper_music(wallpaper, music);
        self.save_settings();
        self.sync_library_overrides();
        let mut toast = None;
        if self
            .supervisor
            .has_active_path(&normalize_wallpaper_key(wallpaper))
            && let Err(message) = self.supervisor.reload(&self.settings)
        {
            toast = Some(UiToast {
                kind: "error".into(),
                message,
            });
        }
        self.push_state_to_ui(toast);
    }

    /// The tray offers "Next Playlist" only when there is a playlist to go to.
    fn sync_tray_playlists(&self) {
        let has_playlists = filled_playlists(&self.settings).next().is_some();
        if let Some(tray) = &self.tray {
            tray.set_has_playlists(has_playlists);
        }
    }

    fn push_state_to_ui(&self, toast: Option<UiToast>) {
        let Some(ref session) = self.session else {
            return;
        };
        let toast = toast_with_save_error(toast, self.save_error.take());
        let monitors = enumerate_monitors().unwrap_or_default();
        let installed_ids: BTreeSet<String> = self.library.iter().map(|w| w.id.clone()).collect();
        let snapshot = UiStateSnapshot {
            library: self.library.clone(),
            scanned_roots: self.scanned_roots.clone(),
            monitors: build_monitor_items(&monitors, &self.settings),
            settings: UiSettingsDto::from(&self.settings),
            status: self.supervisor.status(&self.settings),
            accent: self.accent.clone(),
            config_path: self.config_path.to_string_lossy().into_owned(),
            app_version: CURRENT_VERSION.to_string(),
            we_installed: self.we_installed,
            is_portable_install: is_portable_install(),
            widgets_hint: self.points_out_widgets(),
            importing_favorites: self.steam_import.is_some(),
            catalog: list_free_catalog(&installed_ids),
            update_info: self.latest_update.clone(),
            toast,
        };
        session.push_state(&snapshot);
        self.push_trial();
        #[cfg(windows)]
        session.push_vulkan_notice();
        #[cfg(target_os = "linux")]
        if let Some(setup) = &self.setup {
            session.push_setup(setup.notice());
        }
    }

    /// Whether to point out the Widgets tab. Only while the version that brought attention to it is
    /// the current one, once, and not to someone who has had widgets.
    fn points_out_widgets(&self) -> bool {
        #[cfg(windows)]
        {
            is_widgets_release(CURRENT_VERSION)
                && !self.settings.widgets_tab_seen
                && !self.widgets.ever_used()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn handle_tray(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::OpenUi => {
                if let Err(err) = self.open_or_focus_window() {
                    tracing::error!("failed to reopen UI window: {err}");
                }
            }
            TrayCommand::NextWallpaper => {
                self.advance_playlist();
            }
            #[cfg(target_os = "linux")]
            TrayCommand::PreviousWallpaper => self.open_previous(),
            #[cfg(target_os = "linux")]
            TrayCommand::OpenRecent(path) => self.open_recent(Some(&path)),
            TrayCommand::NextPlaylist => {
                self.next_playlist();
            }
            TrayCommand::TogglePause => {
                let next = !self.supervisor.is_paused();
                let res = self.supervisor.set_paused(next, &self.settings);
                self.sync_tray_tooltip();
                let toast = match res {
                    Ok(()) => Some(UiToast {
                        kind: "info".into(),
                        message: if next {
                            if self.supervisor.has_live_workers() {
                                self.tr_ui("status.paused", "Paused")
                            } else {
                                self.tr_ui("toast.wallpaperPaused", "Wallpaper paused (0% GPU)")
                            }
                        } else {
                            self.tr_ui("toast.wallpaperResumed", "Wallpaper resumed")
                        },
                    }),
                    Err(e) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                };
                self.push_state_to_ui(toast);
            }
            TrayCommand::ToggleMute => {
                self.settings.muted = !self.settings.muted;
                self.save_settings();
                let _ = self.supervisor.update_sound(&self.settings);
                self.sync_tray_tooltip();
                self.push_state_to_ui(Some(UiToast {
                    kind: "info".into(),
                    message: if self.settings.muted {
                        self.tr_ui("toast.audioMuted", "Audio muted")
                    } else {
                        self.tr_ui("toast.audioUnmuted", "Audio unmuted")
                    },
                }));
            }
            TrayCommand::Reload => {
                let res = self.supervisor.reload(&self.settings);
                self.sync_tray_tooltip();
                let toast = match res {
                    Ok(()) => Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui("toast.wallpaperReloaded", "Wallpaper reloaded"),
                    }),
                    Err(e) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                };
                self.push_state_to_ui(toast);
            }
            TrayCommand::Exit => {
                tracing::info!("exit chosen from the tray menu");
                self.running = false;
            }
        }
    }

    /// Whether `settings.json` can hold `path`; says so if not. One path that is not Unicode
    /// would make every later save fail.
    fn can_store_path(&mut self, path: &std::path::Path) -> bool {
        if path.to_str().is_some() {
            return true;
        }
        let shown = path.display().to_string();
        let message = self.tr_ui_fmt(
            "toast.pathNotUnicode",
            "This name is not valid Unicode, so it cannot be added: {path}",
            &[("path", shown.as_str())],
        );
        self.push_state_to_ui(Some(UiToast {
            kind: "error".into(),
            message,
        }));
        false
    }

    fn handle_ipc(&mut self, req: UiRequest) {
        match req {
            UiRequest::Bootstrap => {
                let toast = self.startup_toast.take();
                self.push_state_to_ui(toast);
            }
            UiRequest::SetLanguage { language } => {
                self.settings.language = match language.as_str() {
                    "zh-CN" => "zh-CN",
                    "zh-TW" => "zh-TW",
                    "tr" => "tr",
                    "es" => "es",
                    "pt-BR" => "pt-BR",
                    "vi" => "vi",
                    "ar" => "ar",
                    "fa" => "fa",
                    "fr" => "fr",
                    "ru" => "ru",
                    _ => "en",
                }
                .to_string();
                if let Ok(mut guard) = self.language.write() {
                    *guard = self.settings.language.clone();
                }
                self.sync_tray_language();
                #[cfg(windows)]
                self.restart_widgets();
                self.save_settings();
                self.push_state_to_ui(None);
            }
            UiRequest::RefreshLibrary => {
                self.rescan_library();
                let count = self.library.len().to_string();
                self.push_state_to_ui(Some(UiToast {
                    kind: "ok".into(),
                    message: self.tr_ui_fmt(
                        "toast.libraryRefreshed",
                        "Library refreshed ({count} wallpapers)",
                        &[("count", count.as_str())],
                    ),
                }));
            }
            UiRequest::ApplyWallpaper {
                path,
                title,
                monitor_key,
                save_default,
            } => {
                let wp_path = PathBuf::from(&path);
                let target_mon = monitor_key
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| self.settings.resolved_default_monitor().to_string());
                self.yield_trial(&target_mon);
                self.restart_rotation(&target_mon);
                let mut save_res = Ok(());
                if save_default.unwrap_or(true) {
                    self.assign_wallpaper(&target_mon, wp_path.clone());
                    save_res = self.settings.save(&self.config_path);
                }
                let res = self.supervisor.apply_on_monitor(
                    &target_mon,
                    wp_path,
                    title.clone(),
                    &self.settings,
                );
                self.sync_tray_tooltip();
                // A wallpaper that runs but was not saved is gone after a restart: say so.
                let toast = match res.and(save_res) {
                    Ok(()) => Some(UiToast {
                        kind: "info".into(),
                        message: match title.as_deref() {
                            Some(title) => self.tr_ui_fmt(
                                "toast.starting",
                                "Starting {title}…",
                                &[("title", title)],
                            ),
                            None => self.tr_ui("toast.startingWallpaper", "Starting wallpaper…"),
                        },
                    }),
                    Err(e) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                };
                self.push_state_to_ui(toast);
            }
            #[cfg(target_os = "linux")]
            UiRequest::QuitApp => self.running = false,
            #[cfg(target_os = "linux")]
            UiRequest::EnableGnomeExtension => {
                if let Some(setup) = &self.setup {
                    setup.request_enable();
                }
            }
            UiRequest::StopWallpaper => {
                self.drop_trial();
                self.supervisor.stop();
                self.supervisor.restore_static_wallpapers();
                // Remembered, or the next start would bring the wallpaper back.
                self.settings.wallpapers_stopped = true;
                self.save_settings();
                self.sync_tray_tooltip();
                self.push_state_to_ui(Some(UiToast {
                    kind: "info".into(),
                    message: self.tr_ui("toast.wallpaperStopped", "Wallpaper stopped"),
                }));
            }
            UiRequest::TogglePause => self.handle_tray(TrayCommand::TogglePause),
            UiRequest::ToggleMute => self.handle_tray(TrayCommand::ToggleMute),
            UiRequest::ReloadWallpaper => self.handle_tray(TrayCommand::Reload),
            UiRequest::SaveWallpaperProperties {
                path,
                overrides,
                apply_now,
            } => {
                let wp_path = PathBuf::from(&path);
                self.settings
                    .set_property_overrides_for_path(&wp_path, overrides);
                let save_res = self.settings.save(&self.config_path);
                self.sync_library_overrides();

                let mut reload_err = None;
                if apply_now.unwrap_or(true)
                    && self
                        .supervisor
                        .has_active_path(&normalize_wallpaper_key(&wp_path))
                    && let Err(e) = self
                        .supervisor
                        .reload_wallpaper(&normalize_wallpaper_key(&wp_path), &self.settings)
                {
                    reload_err = Some(e);
                }

                let toast = if let Err(e) = save_res {
                    Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    })
                } else if let Some(e) = reload_err {
                    Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    })
                } else {
                    Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui("toast.propertiesSaved", "Wallpaper properties saved"),
                    })
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::ResetWallpaperProperties { path, apply_now } => {
                let wp_path = PathBuf::from(&path);
                self.settings
                    .set_property_overrides_for_path(&wp_path, BTreeMap::new());
                self.save_settings();
                self.sync_library_overrides();
                if apply_now.unwrap_or(true)
                    && self
                        .supervisor
                        .has_active_path(&normalize_wallpaper_key(&wp_path))
                {
                    let _ = self
                        .supervisor
                        .reload_wallpaper(&normalize_wallpaper_key(&wp_path), &self.settings);
                }
                self.push_state_to_ui(Some(UiToast {
                    kind: "info".into(),
                    message: self.tr_ui("toast.propertiesReset", "Properties reset to defaults"),
                }));
            }
            UiRequest::SaveWallpaperAudio {
                path,
                muted,
                volume,
                apply_now,
            } => {
                let wp_path = PathBuf::from(&path);
                self.settings
                    .set_audio_override_for_path(&wp_path, muted, volume);
                let save_res = self.settings.save(&self.config_path);
                self.sync_library_overrides();

                let mut reload_err = None;
                if apply_now.unwrap_or(true)
                    && self
                        .supervisor
                        .has_active_path(&normalize_wallpaper_key(&wp_path))
                    && let Err(e) = self.supervisor.update_sound(&self.settings)
                {
                    reload_err = Some(e);
                }

                let toast = if let Err(e) = save_res {
                    Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    })
                } else if let Some(e) = reload_err {
                    Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    })
                } else {
                    let msg = if muted {
                        self.tr_ui("toast.wallpaperAudioMuted", "Wallpaper audio muted")
                    } else if let Some(v) = volume {
                        let volume = v.to_string();
                        self.tr_ui_fmt(
                            "toast.wallpaperAudioVolume",
                            "Wallpaper audio set to {volume}%",
                            &[("volume", volume.as_str())],
                        )
                    } else {
                        self.tr_ui("toast.wallpaperAudioEnabled", "Wallpaper audio enabled")
                    };
                    Some(UiToast {
                        kind: "ok".into(),
                        message: msg,
                    })
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::PickWallpaperMusic { path } => {
                let owner = self.session.as_ref().map(|s| s.window.raw_hwnd());
                let language = self.settings.language.clone();
                if let Some(chosen) = pick_music_file_dialog(owner, &language)
                    && chosen.is_file()
                    && self.can_store_path(&chosen)
                {
                    self.set_wallpaper_music(std::path::Path::new(&path), Some(chosen));
                }
            }
            UiRequest::ClearWallpaperMusic { path } => {
                self.set_wallpaper_music(std::path::Path::new(&path), None);
            }
            UiRequest::SaveWallpaperDisplay {
                path,
                alignment,
                also_align,
                playback_speed,
                saturation,
                hue,
                brightness,
                contrast,
                gamma,
                flip_x,
                flip_y,
                position_x,
                position_y,
                zoom,
                stop_after,
                apply_now,
            } => {
                let wp_path = PathBuf::from(&path);
                let mut disp = self.settings.display_override_for_path(&wp_path);
                disp.alignment = alignment;
                disp.playback_speed = playback_speed;
                if let Some(v) = saturation {
                    disp.saturation = v;
                }
                if let Some(v) = hue {
                    disp.hue = v;
                }
                if let Some(v) = brightness {
                    disp.brightness = v;
                }
                if let Some(v) = contrast {
                    disp.contrast = v;
                }
                if let Some(v) = gamma {
                    disp.gamma = v;
                }
                if let Some(v) = flip_x {
                    disp.flip_x = v;
                }
                if let Some(v) = flip_y {
                    disp.flip_y = v;
                }
                if let Some(v) = position_x {
                    disp.position_x = v;
                }
                if let Some(v) = position_y {
                    disp.position_y = v;
                }
                if let Some(v) = zoom {
                    disp.zoom = v;
                }
                if let Some(v) = stop_after {
                    // A negative number stands for looping.
                    disp.stop_after = u32::try_from(v).ok();
                }
                let alignment = disp.alignment.clone();
                self.settings
                    .set_full_display_override_for_path(&wp_path, disp);
                for other in also_align.iter().map(std::path::Path::new) {
                    let mut disp = self.settings.display_override_for_path(other);
                    disp.alignment.clone_from(&alignment);
                    self.settings
                        .set_full_display_override_for_path(other, disp);
                }
                self.sync_global_hotkeys();
                let save_res = self.settings.save(&self.config_path);
                self.sync_library_overrides();

                let mut reload_err = None;
                let was_active = std::iter::once(wp_path.as_path())
                    .chain(also_align.iter().map(std::path::Path::new))
                    .any(|path| {
                        self.supervisor
                            .has_active_path(&normalize_wallpaper_key(path))
                    });
                if apply_now.unwrap_or(true) && was_active {
                    if let Err(e) = self.supervisor.reload(&self.settings) {
                        reload_err = Some(e);
                    } else if self.settings.sync_windows_wallpaper
                        || self.settings.sync_windows_lockscreen
                    {
                        self.supervisor.sync_active_static_wallpapers(
                            &self.settings,
                            self.settings.sync_windows_wallpaper,
                            self.settings.sync_windows_lockscreen,
                        );
                    }
                }

                let toast = match (save_res, reload_err) {
                    (Err(e), _) | (_, Some(e)) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                    (Ok(()), None) => Some(UiToast {
                        kind: "ok".into(),
                        message: if also_align.is_empty() {
                            self.tr_ui("toast.displaySaved", "Display alignment & speed saved")
                        } else {
                            let count = (also_align.len() + 1).to_string();
                            self.tr_ui_fmt(
                                "toast.alignedCount",
                                "Alignment set for {count} wallpapers",
                                &[("count", count.as_str())],
                            )
                        },
                    }),
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::SetDisplayMode { mode } => {
                self.end_trial();
                self.settings.display_mode = mode;
                self.settings.sanitize();
                let mut reload_err = None;
                if self.settings.display_mode == "span" || self.settings.display_mode == "clone" {
                    if let Some(active) = self.supervisor.active_path().map(PathBuf::from) {
                        let title = self.find_title_for_path(&active);
                        self.assign_wallpaper("default", active.clone());
                        if let Err(e) = self.supervisor.apply(active, title, &self.settings) {
                            reload_err = Some(e);
                        }
                    }
                } else if let Err(e) = self.supervisor.reload(&self.settings) {
                    reload_err = Some(e);
                } else if self.settings.sync_windows_wallpaper {
                    self.supervisor
                        .sync_active_static_wallpapers(&self.settings, true, false);
                }
                let save_res = self.settings.save(&self.config_path);
                self.sync_tray_tooltip();
                let mode_label = match self.settings.display_mode.as_str() {
                    "span" => self.tr_ui("displayMode.span", "Stretch / Span across all displays"),
                    "clone" => self.tr_ui("displayMode.clone", "Clone across all displays"),
                    _ => self.tr_ui("displayMode.perMonitor", "Independent per display"),
                };
                let toast = match (save_res, reload_err) {
                    (Err(e), _) | (_, Some(e)) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                    (Ok(()), None) => Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui_fmt(
                            "toast.displayMode",
                            "Display mode: {mode}",
                            &[("mode", mode_label.as_str())],
                        ),
                    }),
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::SetDefaultMonitor { monitor_key } => {
                self.end_trial();
                let prev_default = self.settings.resolved_default_monitor().to_string();
                self.settings.default_monitor = monitor_key;
                self.settings.sanitize();
                let new_default = self.settings.resolved_default_monitor().to_string();
                let mut reload_err = None;
                // Leaving "All Displays" only changes where the next wallpaper goes.
                if prev_default != new_default
                    && prev_default != "default"
                    && self.settings.display_mode == "per_monitor"
                    && let Some(active) = self
                        .settings
                        .monitors
                        .get(&prev_default)
                        .map(|a| a.wallpaper_path.clone())
                        .filter(|p| p.exists())
                {
                    let title = self.find_title_for_path(&active);
                    if new_default != "default" {
                        self.settings.monitors.remove(&prev_default);
                    }
                    self.assign_wallpaper(&new_default, active.clone());
                    if new_default != "default" {
                        self.supervisor.stop_monitor(&prev_default);
                    }
                    if let Err(e) = self.supervisor.apply_on_monitor(
                        &new_default,
                        active,
                        title,
                        &self.settings,
                    ) {
                        reload_err = Some(e);
                    }
                }
                let save_res = self.settings.save(&self.config_path);
                self.sync_tray_tooltip();
                let label = if new_default == "default" {
                    self.tr_ui("displays.allDisplays", "All Displays")
                } else {
                    new_default
                };
                let toast = match (save_res, reload_err) {
                    (Err(e), _) | (_, Some(e)) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                    (Ok(()), None) => Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui_fmt(
                            "toast.defaultDisplay",
                            "Default display: {label}",
                            &[("label", label.as_str())],
                        ),
                    }),
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::SaveAppRules { rules } => {
                self.settings.app_rules = rules;
                self.settings.sanitize();
                let save_res = self.settings.save(&self.config_path);
                let update_res = self.supervisor.update_sound_and_rules(&self.settings);
                let toast = match (save_res, update_res) {
                    (Err(e), _) | (_, Err(e)) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                    (Ok(()), Ok(())) => {
                        let count = self.settings.app_rules.len();
                        let count_text = count.to_string();
                        let message = if count == 1 {
                            self.tr_ui_fmt(
                                "toast.appRulesSavedOne",
                                "Application rules saved ({count} rule)",
                                &[("count", count_text.as_str())],
                            )
                        } else {
                            self.tr_ui_fmt(
                                "toast.appRulesSavedMany",
                                "Application rules saved ({count} rules)",
                                &[("count", count_text.as_str())],
                            )
                        };
                        Some(UiToast {
                            kind: "ok".into(),
                            message,
                        })
                    }
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::SavePlaylists {
                playlists,
                active_playlist_id,
                interval_minutes,
                favorites_only,
                shuffle,
                change_on_start,
            } => {
                self.settings.playlists = playlists;
                self.settings.active_playlist_id = active_playlist_id;
                if let Some(mins) = interval_minutes {
                    self.set_playlist_interval(mins);
                }
                if let Some(favorites_only) = favorites_only {
                    self.settings.playlist_favorites_only = favorites_only;
                }
                if let Some(shuffle) = shuffle {
                    self.settings.playlist_shuffle = shuffle;
                }
                if let Some(change) = change_on_start {
                    self.settings.playlist_change_on_start = change;
                }
                self.settings.sanitize();
                let save_res = self.settings.save(&self.config_path);
                // A deleted playlist takes its shortcuts with it.
                #[cfg(windows)]
                self.sync_shortcuts();
                let toast = match save_res {
                    Ok(()) => Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui("toast.playlistsUpdated", "Playlists updated"),
                    }),
                    Err(e) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::PlayPlaylist {
                id,
                favorites,
                monitor,
                interval_minutes,
            } => {
                if id.is_none() {
                    self.settings.playlist_favorites_only = favorites;
                }
                let per_monitor = self
                    .settings
                    .display_mode
                    .eq_ignore_ascii_case("per_monitor");
                match monitor.filter(|_| per_monitor) {
                    Some(display) => {
                        self.settings.set_monitor_playlist(
                            display.clone(),
                            frame_scene::MonitorPlaylistConfig {
                                playlist_id: Some(
                                    id.unwrap_or_else(|| MONITOR_PLAYLIST_ALL.to_string()),
                                ),
                                interval_minutes: Some(interval_minutes.min(1440)),
                            },
                        );
                        self.play_on(display);
                    }
                    None => {
                        // On all displays: none keeps a list or a time of its own.
                        self.settings.monitor_playlists.clear();
                        self.set_playlist_interval(interval_minutes);
                        self.show_playlist(id);
                    }
                }
            }
            UiRequest::WidgetsTabSeen => {
                if !std::mem::replace(&mut self.settings.widgets_tab_seen, true) {
                    self.save_settings();
                }
            }
            UiRequest::SaveDayPlaylists { enabled, times } => {
                let day = &mut self.settings.day_playlists;
                day.enabled = enabled;
                day.times = times;
                if !enabled {
                    // Switched on again, the time it is then counts at once.
                    day.applied.clear();
                }
                self.settings.sanitize();
                self.save_settings();
                // Look at the clock now, not only after the usual wait.
                self.rotation_check = Instant::now();
                self.push_state_to_ui(None);
            }
            UiRequest::SaveOledCare {
                enabled,
                max_minutes,
                excluded_displays,
            } => {
                let care = &mut self.settings.oled_care;
                care.enabled = enabled;
                care.max_minutes = max_minutes;
                care.excluded_displays = excluded_displays;
                if !enabled {
                    care.shown.clear();
                }
                self.settings.sanitize();
                self.save_settings();
                // Look at the displays now, not only after the usual wait.
                self.rotation_check = Instant::now();
                self.push_state_to_ui(Some(UiToast {
                    kind: "ok".into(),
                    message: self.tr_ui("toast.oledCareUpdated", "OLED care updated"),
                }));
            }
            UiRequest::SaveShortcuts { shortcuts } => {
                self.settings.shortcuts = shortcuts;
                self.settings.sanitize();
                let save_res = self.settings.save(&self.config_path);
                #[cfg(windows)]
                let taken = self.sync_shortcuts();
                #[cfg(not(windows))]
                let taken: Vec<String> = Vec::new();
                let toast = match save_res {
                    Err(message) => Some(UiToast {
                        kind: "error".into(),
                        message,
                    }),
                    Ok(()) if !taken.is_empty() => Some(UiToast {
                        kind: "error".into(),
                        message: self.tr_ui_fmt(
                            "toast.shortcutTaken",
                            "{keys} is already used by another program",
                            &[("keys", &taken.join(", "))],
                        ),
                    }),
                    Ok(()) => None,
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::SaveFolders {
                folders,
                hide_in_all,
            } => {
                self.settings.library_folders = folders;
                if let Some(hide) = hide_in_all {
                    self.settings.hide_foldered_in_all = hide;
                }
                self.settings.sanitize();
                let toast = self
                    .settings
                    .save(&self.config_path)
                    .err()
                    .map(|message| UiToast {
                        kind: "error".into(),
                        message,
                    });
                self.push_state_to_ui(toast);
            }
            UiRequest::NextWallpaper => {
                self.advance_playlist();
            }
            UiRequest::NextWallpaperForMonitor { monitor_key } => {
                let target = monitor_key.trim().to_string();
                if !target.is_empty() {
                    self.playlist_last_cycles
                        .insert(target.clone(), Instant::now());
                    self.advance_playlist_for_targets(&[target], true);
                }
            }
            UiRequest::SetMonitorPlaylist {
                monitor_key,
                playlist_id,
                interval_minutes,
            } => {
                let key = monitor_key.trim().to_string();
                if !key.is_empty() {
                    self.settings.set_monitor_playlist(
                        key.clone(),
                        MonitorPlaylistConfig {
                            playlist_id,
                            interval_minutes,
                        },
                    );
                    self.playlist_last_cycles.insert(key, Instant::now());
                    let save_res = self.settings.save(&self.config_path);
                    let toast = match save_res {
                        Ok(()) => Some(UiToast {
                            kind: "ok".into(),
                            message: self
                                .tr_ui("toast.displayPlaylistUpdated", "Display playlist updated"),
                        }),
                        Err(e) => Some(UiToast {
                            kind: "error".into(),
                            message: e,
                        }),
                    };
                    self.push_state_to_ui(toast);
                }
            }
            UiRequest::HideWallpaper { path } => {
                let wp_path = PathBuf::from(&path);
                let norm = normalize_wallpaper_key(&wp_path);
                self.end_trial_using(&norm);
                self.supervisor.stop_wallpaper(&norm);
                self.sync_tray_tooltip();
                self.settings.hide_wallpaper(&wp_path);
                self.unassign_wallpaper(&norm);
                self.save_settings();
                self.rescan_library();
                self.push_state_to_ui(Some(UiToast {
                    kind: "info".into(),
                    message: self.tr_ui(
                        "toast.hiddenFromLibrary",
                        "Hidden from library (restore anytime in Settings)",
                    ),
                }));
            }
            UiRequest::ImportWallpaperEngine => {
                let toast = self.import_wallpaper_engine();
                self.push_state_to_ui(Some(toast));
            }
            UiRequest::ImportSteamFavorites { profile } => self.import_steam_favorites(&profile),
            UiRequest::RestoreHiddenWallpapers => {
                let restored = self.settings.clear_hidden_wallpapers();
                self.save_settings();
                self.rescan_library();
                let count_s = restored.to_string();
                self.push_state_to_ui(Some(UiToast {
                    kind: "ok".into(),
                    message: self.tr_ui_fmt(
                        "toast.restoredHidden",
                        "Restored {count} hidden wallpapers",
                        &[("count", count_s.as_str())],
                    ),
                }));
            }
            UiRequest::HideWePresets { hide } => {
                self.settings.hide_we_presets = hide;
                self.save_settings();
                self.rescan_library();
                self.push_state_to_ui(None);
            }
            UiRequest::FindSound { paths } => {
                look_into(paths, self.sound_tx.clone(), frame_scene::has_sound);
            }
            UiRequest::Measure { paths } => {
                look_into(paths, self.measured_tx.clone(), measure);
            }
            UiRequest::DeleteDownloadedWallpaper { path } => {
                let wp_path = PathBuf::from(&path);
                if !is_managed_deletable_path(&wp_path, &self.settings) {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: self.tr_ui(
                            "toast.deleteNotAllowed",
                            "Only downloaded or Free Catalog wallpapers can be deleted from disk",
                        ),
                    }));
                } else {
                    let norm = normalize_wallpaper_key(&wp_path);
                    self.end_trial_using(&norm);
                    let stopped = self.supervisor.stop_wallpaper(&norm);
                    self.sync_tray_tooltip();
                    let del_res = if wp_path.is_dir() {
                        std::fs::remove_dir_all(&wp_path)
                    } else {
                        std::fs::remove_file(&wp_path)
                    };
                    match del_res {
                        Ok(()) => {
                            self.settings.remove_imported_wallpaper(&wp_path);
                            self.forget_wallpaper(&norm);
                            self.save_settings();
                            self.rescan_library();
                            self.push_state_to_ui(Some(UiToast {
                                kind: "ok".into(),
                                message: self
                                    .tr_ui("toast.deletedFromDisk", "Deleted wallpaper from disk"),
                            }));
                        }
                        Err(e) => {
                            // Whatever is left decides: a wallpaper that is still whole plays on.
                            self.rescan_library();
                            if let Some(wp) = self.library.iter().find(|w| w.norm_key == norm) {
                                let title = wp.title.clone();
                                for key in &stopped {
                                    if let Err(err) = self.supervisor.apply_on_monitor(
                                        key,
                                        wp_path.clone(),
                                        Some(title.clone()),
                                        &self.settings,
                                    ) {
                                        tracing::warn!("could not restart the wallpaper: {err}");
                                    }
                                }
                                self.sync_tray_tooltip();
                            }
                            self.push_state_to_ui(Some(UiToast {
                                kind: "error".into(),
                                message: self.tr_ui_fmt(
                                    "toast.deleteFailed",
                                    "Delete failed: {error}",
                                    &[("error", e.to_string().as_str())],
                                ),
                            }));
                        }
                    }
                }
            }
            UiRequest::Picker { action } => self.handle_picker(action),
            UiRequest::PickerDrop { paths } => self.open_dropped(paths),
            UiRequest::ImportDroppedPaths { paths } => {
                let mut added = 0usize;
                let mut added_folders = 0usize;
                let mut last_name = String::new();
                let mut failed = None;
                for raw in paths {
                    let chosen = PathBuf::from(&raw);
                    if !chosen.exists() {
                        continue;
                    }
                    let target = if chosen.is_dir() {
                        if !is_single_wallpaper_project_dir(&chosen) {
                            // Collection folder holding multiple videos/images/projects: add as a
                            // scanned library folder so every wallpaper inside appears individually.
                            self.settings.remove_imported_wallpaper(&chosen);
                            if !self.settings.extra_library_dirs.contains(&chosen) {
                                self.settings.extra_library_dirs.push(chosen.clone());
                            }
                            if let Some(n) = chosen.file_name().and_then(|s| s.to_str()) {
                                last_name = n.to_string();
                            }
                            added_folders += 1;
                            continue;
                        }
                        chosen
                    } else if crate::archive::is_supported_archive(&chosen) {
                        match crate::archive::extract_wallpaper_archive(&chosen) {
                            Ok(extracted) => {
                                last_name = extracted.title;
                                added += extracted.wallpapers;
                                continue;
                            }
                            Err(err) => {
                                failed = Some(err);
                                continue;
                            }
                        }
                    } else {
                        let ext = chosen
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        let fname = chosen
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if matches!(
                            fname.as_str(),
                            "project.json" | "livelyinfo.json" | "scene.json"
                        ) || ext == "pkg"
                        {
                            chosen
                                .parent()
                                .map(std::path::Path::to_path_buf)
                                .unwrap_or(chosen)
                        } else if is_importable_file(&chosen) {
                            chosen
                        } else {
                            continue;
                        }
                    };
                    if let Some(n) = target.file_name().and_then(|s| s.to_str()) {
                        last_name = n.to_string();
                    }
                    if self.settings.add_imported_wallpaper(target) {
                        added += 1;
                    }
                }
                let toast = if added > 0 || added_folders > 0 {
                    self.save_settings();
                    let before_count = self.library.len();
                    self.rescan_library();
                    let delta = self.library.len().saturating_sub(before_count);
                    let msg = if added_folders > 0 && added == 0 {
                        let count_str = delta.to_string();
                        self.tr_ui_fmt(
                            "toast.importedFolder",
                            "Imported folder {name} ({count} wallpapers)",
                            &[("name", last_name.as_str()), ("count", count_str.as_str())],
                        )
                    } else if added == 1 {
                        self.tr_ui_fmt(
                            "toast.imported",
                            "Imported {name}",
                            &[("name", last_name.as_str())],
                        )
                    } else {
                        let total = if added_folders > 0 {
                            delta.max(added)
                        } else {
                            added
                        };
                        let count = total.to_string();
                        self.tr_ui_fmt(
                            "toast.importedCount",
                            "Imported {count} wallpapers",
                            &[("count", count.as_str())],
                        )
                    };
                    UiToast {
                        kind: "ok".into(),
                        message: msg,
                    }
                } else {
                    UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "toast.dropNoNew",
                            "No new supported wallpaper files found in drop",
                        ),
                    }
                };
                // One message fits on screen, and the one about a broken archive matters most.
                self.push_state_to_ui(Some(match failed {
                    Some(message) => UiToast {
                        kind: "error".into(),
                        message,
                    },
                    None => toast,
                }));
            }
            UiRequest::ImportPastedImage { data, title } => {
                let root = crate::sources::external_downloads_dir();
                let toast = match crate::paste::save_pasted_picture(&root, &data, &title) {
                    Ok(_) => {
                        self.rescan_library();
                        UiToast {
                            kind: "ok".into(),
                            message: self.tr_ui_fmt(
                                "toast.imported",
                                "Imported {name}",
                                &[("name", title.as_str())],
                            ),
                        }
                    }
                    Err(err) => UiToast {
                        kind: "error".into(),
                        message: self.tr_ui_fmt(
                            "toast.pasteFailed",
                            "Could not paste the image: {error}",
                            &[("error", err.as_str())],
                        ),
                    },
                };
                self.push_state_to_ui(Some(toast));
            }
            UiRequest::SaveSettings {
                quality_preset,
                target_fps,
                render_scale_percent,
                particle_density_percent,
                bloom_enabled,
                shadow_quality,
                reflections_enabled,
                ssao_enabled,
                master_volume,
                muted,
                pause_on_fullscreen,
                pause_on_maximized,
                pause_on_battery_saver,
                pause_on_battery,
                pause_on_energy_saver,
                pause_free_memory,
                wallpaper_cache,
                smooth_transition,
                mute_on_other_audio,
                mute_on_fullscreen,
                mute_on_maximized,
                pause_on_focus,
                pause_all_displays,
                resume_audio_minutes,
                display_mode,
                default_monitor,
                global_hotkeys_enabled,
                high_perf_gpu,
                single_decode_clone,
                close_to_tray,
                hide_desktop_icons_minutes,
                hide_taskbar_when_idle,
                parallax_off,
                sound_reaction_off,
                start_with_windows,
                allow_web_redirects,
                allow_web_pointer_input,
                sync_windows_wallpaper,
                sync_windows_lockscreen,
                check_for_updates,
                playlist_interval_minutes,
                playlist_favorites_only,
                playlist_shuffle,
                language,
                we_assets_override,
                youtube_proxy,
                steam_profile,
                default_alignment,
                extra_library_dirs,
            } => {
                let before = self.settings.clone();
                let old_extra = self.settings.extra_library_dirs.clone();
                let old_assets = self.settings.we_assets_override.clone();
                // Either change saves what runs now as an assignment.
                if display_mode
                    .as_ref()
                    .is_some_and(|m| *m != self.settings.display_mode)
                    || default_monitor
                        .as_ref()
                        .is_some_and(|m| m.trim() != self.settings.resolved_default_monitor())
                {
                    self.end_trial();
                }
                let old_sync_desktop = self.settings.sync_windows_wallpaper;
                let old_sync_lockscreen = self.settings.sync_windows_lockscreen;

                if let Some(preset) = quality_preset {
                    self.settings.quality_preset = preset;
                }
                self.settings.target_fps = target_fps.clamp(1, 240);
                if let Some(scale) = render_scale_percent {
                    self.settings.render_scale_percent = scale;
                }
                if let Some(pd) = particle_density_percent {
                    self.settings.particle_density_percent = pd;
                }
                if let Some(bloom) = bloom_enabled {
                    self.settings.bloom_enabled = bloom;
                }
                if let Some(sq) = shadow_quality {
                    self.settings.shadow_quality = sq;
                }
                if let Some(refl) = reflections_enabled {
                    self.settings.reflections_enabled = refl;
                }
                if let Some(ssao) = ssao_enabled {
                    self.settings.ssao_enabled = ssao;
                }
                self.settings.master_volume = master_volume.min(100);
                self.settings.muted = muted;
                self.settings.pause_on_fullscreen = pause_on_fullscreen;
                self.settings.pause_on_maximized = pause_on_maximized;
                self.settings.pause_on_battery_saver = pause_on_battery_saver;
                if let Some(pb) = pause_on_battery {
                    self.settings.pause_on_battery = pb;
                }
                if let Some(energy) = pause_on_energy_saver {
                    self.settings.pause_on_energy_saver = energy;
                }
                if let Some(pfm) = pause_free_memory {
                    self.settings.pause_free_memory = pfm;
                }
                if let Some(smooth) = smooth_transition {
                    self.settings.smooth_transition = smooth;
                }
                if let Some(cache) = wallpaper_cache {
                    self.settings.wallpaper_cache = cache;
                }
                if let Some(mo) = mute_on_other_audio {
                    self.settings.mute_on_other_audio = mo;
                }
                if let Some(mute) = mute_on_fullscreen {
                    self.settings.mute_on_fullscreen = mute;
                }
                if let Some(mute) = mute_on_maximized {
                    self.settings.mute_on_maximized = mute;
                }
                if let Some(focus) = pause_on_focus {
                    self.settings.pause_on_focus = focus;
                }
                if let Some(all) = pause_all_displays {
                    self.settings.pause_all_displays = all;
                }
                if let Some(minutes) = resume_audio_minutes {
                    self.settings.resume_audio_minutes = minutes.min(1440);
                }
                if let Some(dm) = display_mode {
                    self.settings.display_mode = dm;
                }
                let mut rescoped_monitor: Option<(String, String, PathBuf)> = None;
                if let Some(def_mon) = default_monitor {
                    let prev_default = self.settings.resolved_default_monitor().to_string();
                    self.settings.default_monitor = def_mon;
                    self.settings.sanitize();
                    let new_default = self.settings.resolved_default_monitor().to_string();
                    if prev_default != new_default
                        && prev_default != "default"
                        && self.settings.display_mode == "per_monitor"
                        && let Some(active) = self
                            .settings
                            .monitors
                            .get(&prev_default)
                            .map(|a| a.wallpaper_path.clone())
                            .filter(|p| p.exists())
                    {
                        if new_default != "default" {
                            self.settings.monitors.remove(&prev_default);
                        }
                        self.assign_wallpaper(&new_default, active.clone());
                        rescoped_monitor = Some((prev_default, new_default, active));
                    }
                }
                if let Some(hk) = global_hotkeys_enabled {
                    self.settings.global_hotkeys_enabled = hk;
                }
                self.settings.high_perf_gpu = high_perf_gpu;
                if let Some(v) = allow_web_redirects {
                    self.settings.allow_web_redirects = v;
                }
                if let Some(v) = allow_web_pointer_input {
                    self.settings.allow_web_pointer_input = v;
                }
                if let Some(single) = single_decode_clone {
                    self.settings.single_decode_clone = single;
                }
                if let Some(mins) = hide_desktop_icons_minutes {
                    self.settings.hide_desktop_icons_minutes = mins.min(1440);
                }
                if let Some(hide) = hide_taskbar_when_idle {
                    self.settings.hide_taskbar_when_idle = hide;
                }
                if let Some(off) = parallax_off {
                    self.settings.parallax_off = off;
                }
                if let Some(off) = sound_reaction_off {
                    self.settings.sound_reaction_off = off;
                }
                if let Some(ct) = close_to_tray {
                    self.settings.close_to_tray = ct;
                }
                let mut autostart_err: Option<String> = None;
                if let Some(sw) = start_with_windows
                    && (sw || sw != self.settings.start_with_windows)
                {
                    match crate::autostart::set_autostart_enabled(sw) {
                        Ok(()) => self.settings.start_with_windows = sw,
                        Err(err) => autostart_err = Some(err),
                    }
                }
                if let Some(sd) = sync_windows_wallpaper {
                    self.settings.sync_windows_wallpaper = sd;
                }
                if let Some(sl) = sync_windows_lockscreen {
                    self.settings.sync_windows_lockscreen = sl;
                }
                if let Some(upd_chk) = check_for_updates {
                    self.settings.check_for_updates = upd_chk;
                }
                if let Some(mins) = playlist_interval_minutes {
                    self.set_playlist_interval(mins);
                }
                if let Some(fav_only) = playlist_favorites_only {
                    self.settings.playlist_favorites_only = fav_only;
                }
                if let Some(shuf) = playlist_shuffle {
                    self.settings.playlist_shuffle = shuf;
                }
                if let Some(lang) = language {
                    self.settings.language = lang;
                }
                if let Some(proxy) = youtube_proxy {
                    let proxy = proxy.trim();
                    if proxy.is_empty() || frame_scene::http_proxy(proxy).is_some() {
                        self.settings.youtube_proxy = proxy.to_string();
                    } else {
                        autostart_err = autostart_err.or_else(|| {
                            Some(self.tr_ui(
                                "toast.badProxy",
                                "The proxy must look like http://host:port",
                            ))
                        });
                    }
                    crate::youtube::set_proxy(&self.settings.youtube_proxy);
                }
                if let Some(alignment) = default_alignment {
                    self.settings.default_alignment = alignment;
                    self.settings.sanitize();
                    self.sync_library_overrides();
                }
                if let Some(Err(err)) = steam_profile.map(|link| self.set_steam_profile(&link)) {
                    autostart_err = autostart_err.or(Some(err));
                }
                self.settings.we_assets_override = we_assets_override
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from);
                self.settings.extra_library_dirs = extra_library_dirs
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect();
                self.settings.sanitize();
                if let Ok(mut guard) = self.language.write() {
                    *guard = self.settings.language.clone();
                }
                self.sync_global_hotkeys();
                self.sync_tray_language();
                #[cfg(windows)]
                self.restart_widgets();

                let save_res = self.settings.save(&self.config_path);
                if old_extra != self.settings.extra_library_dirs
                    || old_assets != self.settings.we_assets_override
                {
                    self.rescan_library();
                }
                let reload_res = if let Some((prev_mon, new_mon, active)) = rescoped_monitor {
                    let title = self.find_title_for_path(&active);
                    if new_mon != "default" {
                        self.supervisor.stop_monitor(&prev_mon);
                    }
                    self.supervisor
                        .apply_on_monitor(&new_mon, active, title, &self.settings)
                } else if self.settings.same_for_running_wallpapers(&before) {
                    self.supervisor.update_sound_and_rules(&self.settings)
                } else {
                    self.supervisor.reload(&self.settings)
                };
                if old_sync_desktop && !self.settings.sync_windows_wallpaper {
                    self.supervisor.restore_static_desktop();
                }
                if old_sync_lockscreen && !self.settings.sync_windows_lockscreen {
                    self.supervisor.restore_static_lockscreen();
                }
                let newly_enabled_desktop =
                    !old_sync_desktop && self.settings.sync_windows_wallpaper;
                let newly_enabled_lockscreen =
                    !old_sync_lockscreen && self.settings.sync_windows_lockscreen;
                if newly_enabled_desktop || newly_enabled_lockscreen {
                    self.supervisor.sync_active_static_wallpapers(
                        &self.settings,
                        newly_enabled_desktop,
                        newly_enabled_lockscreen,
                    );
                }
                self.sync_tray_tooltip();

                let toast = match (autostart_err, save_res, reload_res) {
                    (Some(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                    (None, Ok(()), Ok(())) => Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui("toast.settingsSaved", "Settings saved and applied"),
                    }),
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::CompleteOnboarding {
                quality_preset,
                target_fps,
                render_scale_percent,
                particle_density_percent,
                bloom_enabled,
                shadow_quality,
                reflections_enabled,
                ssao_enabled,
                pause_on_fullscreen,
                pause_on_maximized,
                pause_on_battery_saver,
                high_perf_gpu,
                close_to_tray,
                start_with_windows,
                sync_windows_wallpaper,
                sync_windows_lockscreen,
            } => {
                let old_sync_desktop = self.settings.sync_windows_wallpaper;
                let old_sync_lockscreen = self.settings.sync_windows_lockscreen;
                if let Some(preset) = quality_preset {
                    self.settings.quality_preset = preset;
                }
                if let Some(fps) = target_fps {
                    self.settings.target_fps = fps.clamp(1, 240);
                }
                if let Some(scale) = render_scale_percent {
                    self.settings.render_scale_percent = scale;
                }
                if let Some(pd) = particle_density_percent {
                    self.settings.particle_density_percent = pd;
                }
                if let Some(bloom) = bloom_enabled {
                    self.settings.bloom_enabled = bloom;
                }
                if let Some(sq) = shadow_quality {
                    self.settings.shadow_quality = sq;
                }
                if let Some(refl) = reflections_enabled {
                    self.settings.reflections_enabled = refl;
                }
                if let Some(ssao) = ssao_enabled {
                    self.settings.ssao_enabled = ssao;
                }
                if let Some(v) = pause_on_fullscreen {
                    self.settings.pause_on_fullscreen = v;
                }
                if let Some(v) = pause_on_maximized {
                    self.settings.pause_on_maximized = v;
                }
                if let Some(v) = pause_on_battery_saver {
                    self.settings.pause_on_battery_saver = v;
                }
                if let Some(v) = high_perf_gpu {
                    self.settings.high_perf_gpu = v;
                }
                if let Some(v) = close_to_tray {
                    self.settings.close_to_tray = v;
                }
                let mut autostart_err: Option<String> = None;
                if let Some(sw) = start_with_windows
                    && (sw || sw != self.settings.start_with_windows)
                {
                    match crate::autostart::set_autostart_enabled(sw) {
                        Ok(()) => self.settings.start_with_windows = sw,
                        Err(err) => autostart_err = Some(err),
                    }
                }
                if let Some(v) = sync_windows_wallpaper {
                    self.settings.sync_windows_wallpaper = v;
                }
                if let Some(v) = sync_windows_lockscreen {
                    self.settings.sync_windows_lockscreen = v;
                }
                self.settings.onboarding_completed = true;
                self.settings.sanitize();
                let save_res = self.settings.save(&self.config_path);
                let _ = self.supervisor.reload(&self.settings);
                if old_sync_desktop && !self.settings.sync_windows_wallpaper {
                    self.supervisor.restore_static_desktop();
                }
                if old_sync_lockscreen && !self.settings.sync_windows_lockscreen {
                    self.supervisor.restore_static_lockscreen();
                }
                let newly_enabled_desktop =
                    !old_sync_desktop && self.settings.sync_windows_wallpaper;
                let newly_enabled_lockscreen =
                    !old_sync_lockscreen && self.settings.sync_windows_lockscreen;
                if newly_enabled_desktop || newly_enabled_lockscreen {
                    self.supervisor.sync_active_static_wallpapers(
                        &self.settings,
                        newly_enabled_desktop,
                        newly_enabled_lockscreen,
                    );
                }
                self.sync_tray_tooltip();

                let toast = match (autostart_err, save_res) {
                    (Some(e), _) | (_, Err(e)) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                    (None, Ok(())) => {
                        let preset =
                            preset_label(&self.settings.language, &self.settings.quality_preset);
                        let fps = self.settings.target_fps.to_string();
                        Some(UiToast {
                            kind: "ok".into(),
                            message: self.tr_ui_fmt(
                                "toast.setupComplete",
                                "Setup complete — {preset} quality @ {fps} FPS",
                                &[("preset", preset), ("fps", fps.as_str())],
                            ),
                        })
                    }
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::SetAutostart { enabled } => {
                let toast = match crate::autostart::set_autostart_enabled(enabled) {
                    Ok(()) => {
                        let tm_disabled =
                            enabled && crate::autostart::is_task_manager_startup_disabled();
                        self.settings.start_with_windows = enabled && !tm_disabled;
                        self.save_settings();
                        if tm_disabled {
                            UiToast {
                                kind: "info".into(),
                                message: self.tr_ui(
                                    "toast.autostartBlockedByTaskManager",
                                    "frame-rust is disabled in Windows Task Manager → Startup apps — enable it there to start with Windows",
                                ),
                            }
                        } else {
                            UiToast {
                                kind: "ok".into(),
                                message: if enabled {
                                    self.tr_ui(
                                        "toast.autostartEnabled",
                                        "Start with Windows enabled",
                                    )
                                } else {
                                    self.tr_ui(
                                        "toast.autostartDisabled",
                                        "Start with Windows disabled",
                                    )
                                },
                            }
                        }
                    }
                    Err(err) => UiToast {
                        kind: "error".into(),
                        message: err,
                    },
                };
                self.push_state_to_ui(Some(toast));
            }
            UiRequest::DismissWorkshopNotice => {
                self.settings.workshop_notice_dismissed = true;
                self.save_settings();
                self.push_state_to_ui(None);
            }
            UiRequest::FetchExternalSource { query } => {
                let tx = self.external_tx.clone();
                let installed_ids: BTreeSet<String> =
                    self.library.iter().map(|w| w.id.clone()).collect();
                std::thread::spawn(move || {
                    let result = fetch_external_source_page(&query, &installed_ids);
                    let _ = tx.send(result);
                    // Show the page now, not at the loop's next timed wake-up.
                    #[cfg(target_os = "linux")]
                    crate::window::wake_main_loop();
                });
            }
            UiRequest::DownloadExternalWallpaper { item, apply } => {
                if !start_download(&mut self.active_external_downloads, &item.id, apply) {
                    return;
                }
                let tx = self.external_dl_tx.clone();
                let ptx = self.external_dl_prog_tx.clone();
                let id = item.id.clone();
                let title = item.title.clone();
                std::thread::spawn(move || {
                    let result = download_external_wallpaper_with_progress(&item, |prog| {
                        let _ = ptx.send(prog);
                    });
                    let _ = tx.send(ExternalDownloadOutcome { id, title, result });
                });
            }
            UiRequest::CheckYtdlp => {
                let tx = self.yt_status_tx.clone();
                std::thread::spawn(move || {
                    let status = check_ytdlp_status();
                    let _ = tx.send(status);
                });
            }
            UiRequest::ProbeYouTubeUrl { url } => {
                // Cancel any previous in-flight probe and allocate a fresh token so stale
                // responses can never un-cancel or overwrite the newer probe.
                self.yt_probe_cancel.store(true, Ordering::Release);
                let cancel = Arc::new(AtomicBool::new(false));
                self.yt_probe_cancel = Arc::clone(&cancel);
                let tx = self.yt_probe_tx.clone();
                std::thread::spawn(move || {
                    let res = probe_youtube_url(&url, Some(&cancel));
                    if !cancel.load(Ordering::Acquire) {
                        let _ = tx.send(res);
                    }
                });
            }
            UiRequest::DownloadYouTubeWallpaper {
                url,
                quality,
                include_audio,
                apply,
            } => {
                if self.yt_task_active {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "yt.toast.downloadInProgress",
                            "A YouTube download is already in progress. Cancel it first.",
                        ),
                    }));
                } else {
                    let parsed_quality = YouTubeQuality::parse(&quality).unwrap_or_default();
                    let req = YouTubeDownloadRequest {
                        url,
                        quality: parsed_quality,
                        include_audio,
                        apply,
                    };
                    let cancel = Arc::new(AtomicBool::new(false));
                    self.yt_dl_cancel = Arc::clone(&cancel);
                    let tx = self.yt_dl_tx.clone();
                    let ptx = self.yt_dl_prog_tx.clone();
                    self.yt_task_active = true;
                    std::thread::spawn(move || {
                        let outcome =
                            download_youtube_wallpaper_with_progress(&req, &cancel, |p| {
                                let _ = ptx.send(p);
                            });
                        let _ = tx.send(outcome);
                    });
                }
            }
            UiRequest::AddYouTubeStream {
                url,
                quality,
                include_audio,
                apply,
            } => {
                if self.yt_task_active {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "yt.toast.taskInProgress",
                            "A YouTube task is already in progress. Cancel it first.",
                        ),
                    }));
                } else {
                    let parsed_quality = YouTubeQuality::parse(&quality).unwrap_or_default();
                    let req = YouTubeDownloadRequest {
                        url,
                        quality: parsed_quality,
                        include_audio,
                        apply,
                    };
                    let cancel = Arc::new(AtomicBool::new(false));
                    self.yt_dl_cancel = Arc::clone(&cancel);
                    let tx = self.yt_dl_tx.clone();
                    self.yt_task_active = true;
                    std::thread::spawn(move || {
                        let outcome = save_youtube_stream_wallpaper(&req, &cancel);
                        let _ = tx.send(outcome);
                    });
                }
            }
            UiRequest::CancelYouTubeTask => {
                self.yt_probe_cancel.store(true, Ordering::Release);
                self.yt_dl_cancel.store(true, Ordering::Release);
            }
            UiRequest::StopMusicWallpaper => {
                if let Ok(dir) = ensure_music_wallpaper_dir() {
                    let norm = normalize_wallpaper_key(&dir);
                    self.supervisor.stop_wallpaper(&norm);
                    self.unassign_wallpaper(&norm);
                    self.save_settings();
                    self.sync_tray_tooltip();
                    self.push_state_to_ui(None);
                }
            }
            UiRequest::PickMusicBackground { mut music } => {
                let owner = self.session.as_ref().map(|s| s.window.raw_hwnd());
                let language = self.settings.language.clone();
                if let Some(path) = pick_wallpaper_file_dialog(owner, &language) {
                    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                    if !path.is_file()
                        || !matches!(
                            ext.to_ascii_lowercase().as_str(),
                            "png" | "jpg" | "jpeg" | "webp"
                        )
                    {
                        self.push_state_to_ui(Some(UiToast {
                            kind: "error".into(),
                            message: self.tr_ui(
                                "toast.musicBackgroundType",
                                "Choose a PNG, JPEG or WebP picture.",
                            ),
                        }));
                        return;
                    }
                    music.background_wallpaper_path = None;
                    music.background_path = Some(path.to_string_lossy().into_owned());
                    self.handle_ipc(UiRequest::SaveMusicSettings {
                        music,
                        apply_if_active: true,
                    });
                }
            }
            UiRequest::SaveMusicSettings {
                music,
                apply_if_active,
            } => {
                self.settings.music = music.to_config();
                let save_res = self.settings.save(&self.config_path);
                let mut reload_err = None;
                if apply_if_active
                    && let Err(e) = self
                        .supervisor
                        .reload_matching(frame_scene::is_music_wallpaper_dir, &self.settings)
                {
                    reload_err = Some(e);
                }
                let toast = match (save_res, reload_err) {
                    (Err(e), _) | (_, Some(e)) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                    (Ok(()), None) => None,
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::ApplyMusicWallpaper { monitor_key, music } => {
                match ensure_music_wallpaper_dir() {
                    Ok(dir) => {
                        if let Some(dto) = music {
                            self.settings.music = dto.to_config();
                        }
                        let target_mon = monitor_key
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| {
                                self.settings.resolved_default_monitor().to_string()
                            });
                        self.yield_trial(&target_mon);
                        self.restart_rotation(&target_mon);
                        self.assign_wallpaper(&target_mon, dir.clone());
                        let save_res = self.settings.save(&self.config_path);
                        let res = self.supervisor.apply_on_monitor(
                            &target_mon,
                            dir,
                            Some("Now Playing (Music)".to_string()),
                            &self.settings,
                        );
                        self.sync_tray_tooltip();
                        let toast = match (save_res, res) {
                            (Err(e), _) | (_, Err(e)) => Some(UiToast {
                                kind: "error".into(),
                                message: e,
                            }),
                            (Ok(()), Ok(())) => Some(UiToast {
                                kind: "ok".into(),
                                message: self
                                    .tr_ui("toast.musicApplied", "Applied Now Playing (Music)"),
                            }),
                        };
                        self.push_state_to_ui(toast);
                    }
                    Err(e) => {
                        self.push_state_to_ui(Some(UiToast {
                            kind: "error".into(),
                            message: e,
                        }));
                    }
                }
            }
            UiRequest::TryWallpaper {
                path,
                title,
                monitor_key,
            } => self.try_wallpaper(&path, title, monitor_key),
            UiRequest::TryExternalWallpaper { item } => self.try_external(item),
            UiRequest::TryCatalogItem { id } => self.try_catalog(&id),
            UiRequest::TryKeep { id } => self.keep_trial(id),
            UiRequest::TryGoBack { id } => self.go_back(id),
            UiRequest::ToggleFavorite { path } => {
                let wp_path = PathBuf::from(&path);
                let now_fav = self.settings.toggle_favorite(&wp_path);
                self.save_settings();
                let norm = normalize_wallpaper_key(&wp_path);
                for item in &mut self.library {
                    if item.norm_key == norm {
                        item.is_favorite = now_fav;
                    }
                }
                self.push_state_to_ui(Some(UiToast {
                    kind: "info".into(),
                    message: if now_fav {
                        self.tr_ui("toast.addedFavorite", "Added to Favorites")
                    } else {
                        self.tr_ui("toast.removedFavorite", "Removed from Favorites")
                    },
                }));
            }
            UiRequest::BrowseFolder { target } => {
                let owner = self.session.as_ref().map(|s| s.window.raw_hwnd());
                let language = self.settings.language.clone();
                let title = if target == "weAssets" {
                    tr_or(
                        &language,
                        "dialog.selectWeAssets",
                        "Select Wallpaper Engine assets folder",
                    )
                } else {
                    tr_or(
                        &language,
                        "dialog.selectLibraryFolder",
                        "Select Wallpaper Library folder",
                    )
                };
                if let Some(chosen) = pick_folder_dialog(owner, title)
                    && self.can_store_path(&chosen)
                {
                    if target == "weAssets" {
                        self.settings.we_assets_override = Some(chosen.clone());
                    } else if !self.settings.extra_library_dirs.contains(&chosen) {
                        self.settings.extra_library_dirs.push(chosen.clone());
                    }
                    self.save_settings();
                    self.rescan_library();
                    let selected = chosen.display().to_string();
                    self.push_state_to_ui(Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui_fmt(
                            "toast.selectedPath",
                            "Selected {path}",
                            &[("path", selected.as_str())],
                        ),
                    }));
                }
            }
            UiRequest::ImportWallpaperFile => {
                let owner = self.session.as_ref().map(|s| s.window.raw_hwnd());
                let language = self.settings.language.clone();
                if let Some(chosen) = pick_wallpaper_file_dialog(owner, &language) {
                    // GTK hands back whatever was typed, even if there is no such file.
                    #[cfg(target_os = "linux")]
                    if !chosen.is_file() {
                        let path = chosen.display().to_string();
                        let message = self.tr_ui_fmt(
                            "toast.importMissing",
                            "No such file: {path}",
                            &[("path", path.as_str())],
                        );
                        self.push_state_to_ui(Some(UiToast {
                            kind: "error".into(),
                            message,
                        }));
                        return;
                    }
                    if crate::archive::is_supported_archive(&chosen) {
                        match crate::archive::extract_wallpaper_archive(&chosen) {
                            Ok(extracted) => {
                                self.rescan_library();
                                let count = extracted.wallpapers.to_string();
                                let message = if extracted.wallpapers > 1 {
                                    self.tr_ui_fmt(
                                        "toast.importedCount",
                                        "Imported {count} wallpapers",
                                        &[("count", count.as_str())],
                                    )
                                } else {
                                    self.tr_ui_fmt(
                                        "toast.extractedArchive",
                                        "Extracted {title} ({kind}) into library",
                                        &[
                                            ("title", extracted.title.as_str()),
                                            ("kind", extracted.kind_label),
                                        ],
                                    )
                                };
                                self.push_state_to_ui(Some(UiToast {
                                    kind: "ok".into(),
                                    message,
                                }));
                            }
                            Err(err) => {
                                self.push_state_to_ui(Some(UiToast {
                                    kind: "error".into(),
                                    message: err,
                                }));
                            }
                        }
                        return;
                    }
                    if !is_importable_file(&chosen) {
                        let name = chosen
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        let message = self.tr_ui_fmt(
                            "toast.importUnsupported",
                            "Unsupported file type: {name}",
                            &[("name", name.as_str())],
                        );
                        self.push_state_to_ui(Some(UiToast {
                            kind: "error".into(),
                            message,
                        }));
                        return;
                    }
                    if !self.can_store_path(&chosen) {
                        return;
                    }
                    // If user picked `project.json` or `scene.pkg` inside a wallpaper folder, import the parent folder.
                    let import_target =
                        if chosen
                            .file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| {
                                n.eq_ignore_ascii_case("project.json")
                                    || n.eq_ignore_ascii_case("scene.json")
                                    || n.eq_ignore_ascii_case(frame_scene::lively::INFO_FILE)
                                    || chosen
                                        .extension()
                                        .is_some_and(|e| e.eq_ignore_ascii_case("pkg"))
                            })
                        {
                            chosen
                                .parent()
                                .map(std::path::Path::to_path_buf)
                                .unwrap_or(chosen)
                        } else {
                            chosen
                        };
                    let name = import_target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("wallpaper")
                        .to_string();
                    self.settings.add_imported_wallpaper(import_target);
                    self.save_settings();
                    self.rescan_library();
                    self.push_state_to_ui(Some(UiToast {
                        kind: "ok".into(),
                        message: self.tr_ui_fmt(
                            "toast.imported",
                            "Imported {name}",
                            &[("name", name.as_str())],
                        ),
                    }));
                }
            }
            UiRequest::ImportWallpaperFolder => {
                let owner = self.session.as_ref().map(|s| s.window.raw_hwnd());
                let language = self.settings.language.clone();
                let title = tr_or(&language, "dialog.importFolder", "Import Wallpaper Folder");
                if let Some(chosen) = pick_folder_dialog(owner, title)
                    && self.can_store_path(&chosen)
                {
                    let name = chosen
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("folder")
                        .to_string();
                    let is_collection = !is_single_wallpaper_project_dir(&chosen);
                    let before_count = self.library.len();
                    if is_collection {
                        // Folder holds multiple standalone videos/images or wallpaper subfolders:
                        // register as a library folder so every wallpaper inside is listed individually.
                        self.settings.remove_imported_wallpaper(&chosen);
                        if !self.settings.extra_library_dirs.contains(&chosen) {
                            self.settings.extra_library_dirs.push(chosen);
                        }
                    } else {
                        self.settings.add_imported_wallpaper(chosen);
                    }
                    self.save_settings();
                    self.rescan_library();
                    let msg = if is_collection {
                        let added = self.library.len().saturating_sub(before_count);
                        let count_str = added.to_string();
                        if added > 0 {
                            self.tr_ui_fmt(
                                "toast.importedFolderCount",
                                "Added folder {name} ({count} wallpapers)",
                                &[("name", name.as_str()), ("count", count_str.as_str())],
                            )
                        } else {
                            self.tr_ui_fmt(
                                "toast.importedFolder",
                                "Imported folder {name}",
                                &[("name", name.as_str())],
                            )
                        }
                    } else {
                        self.tr_ui_fmt(
                            "toast.importedFolder",
                            "Imported folder {name}",
                            &[("name", name.as_str())],
                        )
                    };
                    self.push_state_to_ui(Some(UiToast {
                        kind: "ok".into(),
                        message: msg,
                    }));
                }
            }
            UiRequest::RemoveImported { path } => {
                let wp_path = PathBuf::from(&path);
                let norm = normalize_wallpaper_key(&wp_path);
                self.end_trial_using(&norm);
                self.supervisor.stop_wallpaper(&norm);
                self.sync_tray_tooltip();
                if self.settings.remove_imported_wallpaper(&wp_path) {
                    self.forget_wallpaper(&norm);
                    self.save_settings();
                    self.rescan_library();
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "toast.removedImported",
                            "Removed imported wallpaper from library",
                        ),
                    }));
                }
            }
            UiRequest::FetchWorkshop { query } => {
                let tx = self.workshop_tx.clone();
                let installed_ids: BTreeSet<String> =
                    self.library.iter().map(|w| w.id.clone()).collect();
                std::thread::spawn(move || {
                    let result = fetch_workshop_page(&query, &installed_ids);
                    let _ = tx.send(result);
                    // Show the page now, not at the loop's next timed wake-up.
                    #[cfg(target_os = "linux")]
                    crate::window::wake_main_loop();
                });
            }
            UiRequest::OpenSteamWorkshop { id } => match open_in_steam_client(&id) {
                Ok(()) => {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "toast.openedSteamClient",
                            "Opened in Steam client — subscribe to auto-import when download finishes",
                        ),
                    }));
                }
                Err(err) => {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: err,
                    }));
                }
            },
            UiRequest::OpenSteamWorkshopBrowser { id } => match open_in_browser(&id) {
                Ok(()) => {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "toast.openedWorkshopBrowser",
                            "Opened Steam Workshop page in browser",
                        ),
                    }));
                }
                Err(err) => {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: err,
                    }));
                }
            },
            UiRequest::InstallCatalogItem { id, apply } => match install_catalog_wallpaper(&id) {
                Ok((dir, title)) => {
                    self.rescan_library();
                    let toast = if apply {
                        self.yield_trial("default");
                        self.assign_wallpaper("default", dir.clone());
                        self.save_settings();
                        match self
                            .supervisor
                            .apply(dir, Some(title.clone()), &self.settings)
                        {
                            Ok(()) => {
                                self.sync_tray_tooltip();
                                UiToast {
                                    kind: "ok".into(),
                                    message: self.tr_ui_fmt(
                                        "toast.installedApplied",
                                        "Installed & applied {title}",
                                        &[("title", title.as_str())],
                                    ),
                                }
                            }
                            Err(err) => UiToast {
                                kind: "error".into(),
                                message: self.tr_ui_fmt(
                                    "toast.installedLaunchFailed",
                                    "Installed {title}, launch failed: {error}",
                                    &[("title", title.as_str()), ("error", err.as_str())],
                                ),
                            },
                        }
                    } else {
                        UiToast {
                            kind: "ok".into(),
                            message: self.tr_ui_fmt(
                                "toast.installed",
                                "Installed {title} into library",
                                &[("title", title.as_str())],
                            ),
                        }
                    };
                    self.push_state_to_ui(Some(toast));
                }
                Err(err) => {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: err,
                    }));
                }
            },
            UiRequest::CheckForUpdates => {
                self.upkeep.forget_announced();
                let tx = self.update_tx.clone();
                self.push_state_to_ui(Some(UiToast {
                    kind: "info".into(),
                    message: self.tr_ui(
                        "toast.checkingUpdates",
                        "Checking GitHub Releases for updates…",
                    ),
                }));
                std::thread::spawn(move || {
                    let res = check_for_updates();
                    let _ = tx.send(res);
                });
            }
            UiRequest::InstallUpdate {
                msi_url,
                msi_name,
                release_url,
            } => {
                #[cfg(windows)]
                if is_portable_install()
                    && self
                        .latest_update
                        .as_ref()
                        .is_some_and(|u| u.update_available && u.portable.is_some())
                {
                    if self.update_download_in_flight {
                        return;
                    }
                    self.update_download_in_flight = true;
                    let tx = self.install_update_tx.clone();
                    let ptx = self.update_progress_tx.clone();
                    std::thread::spawn(move || {
                        let result = crate::updater::portable::download(|p| {
                            let _ = ptx.send(p);
                        });
                        if let Err(err) = &result {
                            let _ = ptx.send(UpdateDownloadProgress {
                                stage: "error".into(),
                                percent: 0,
                                downloaded_bytes: 0,
                                total_bytes: 0,
                                message: err.clone(),
                            });
                        }
                        let _ = tx.send(result.map(PendingUpdate::Portable));
                    });
                    return;
                }
                if is_portable_install() {
                    if let Some(url) = release_url {
                        let _ = open_external_uri(&url);
                    }
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "toast.portableUpdateOpened",
                            "Opened GitHub Releases (portable build)",
                        ),
                    }));
                    return;
                }
                if let Some(url) = msi_url {
                    if self.update_download_in_flight {
                        return;
                    }
                    self.update_download_in_flight = true;
                    let tx = self.install_update_tx.clone();
                    let ptx = self.update_progress_tx.clone();
                    let found = self.latest_update.clone();
                    std::thread::spawn(move || {
                        // A newer release may have come out since the one on screen was found.
                        let target = newest_installer(found, check_for_updates());
                        let target = target.as_ref();
                        let (url, msi_name) = match target.and_then(|u| u.msi_url.clone()) {
                            Some(newest) => (newest, target.and_then(|u| u.msi_name.clone())),
                            None => (url, msi_name),
                        };
                        let res = download_msi_with_progress(
                            &url,
                            msi_name.as_deref(),
                            target.and_then(|u| u.msi_size_bytes),
                            target.and_then(|u| u.msi_sha256.as_deref()),
                            target.and_then(|u| u.sha256sums_url.as_deref()),
                            |prog| {
                                let _ = ptx.send(prog);
                            },
                        );
                        let _ = tx.send(res.map(PendingUpdate::Msi));
                    });
                } else if let Some(url) = release_url {
                    let _ = open_external_uri(&url);
                }
            }
            UiRequest::OpenExternalUrl { url } => {
                if let Err(err) = open_external_uri(&url) {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: err,
                    }));
                }
            }
            #[cfg(windows)]
            UiRequest::WidgetsState => self.push_widgets_to_ui(true),
            #[cfg(windows)]
            UiRequest::WidgetsAdd { widgets, monitor } => {
                self.add_widgets(&widgets, monitor.as_deref());
            }
            #[cfg(windows)]
            UiRequest::WidgetsChange { change } => self.change_all_widgets(&change),
            #[cfg(windows)]
            UiRequest::WidgetSwap { id, widget } => self.swap_widget(&id, &widget),
            #[cfg(windows)]
            UiRequest::WidgetDuplicate { id } => self.duplicate_widget(&id),
            #[cfg(windows)]
            UiRequest::WidgetRestore { instance, place } => self.restore_widget(*instance, place),
            #[cfg(windows)]
            UiRequest::WidgetMove { id, monitor, x, y } => self.move_widget(&id, monitor, x, y),
            #[cfg(windows)]
            UiRequest::WidgetLayoutSave { name } => self.save_widget_layout(&name),
            #[cfg(windows)]
            UiRequest::WidgetLayoutLoad { name } => self.load_widget_layout(&name),
            #[cfg(windows)]
            UiRequest::WidgetLayoutRemove { name } => self.remove_widget_layout(&name),
            #[cfg(windows)]
            UiRequest::WidgetChange { id, change } => self.change_widget(&id, change),
            #[cfg(windows)]
            UiRequest::WidgetRemove { id } => self.remove_widget(&id),
            #[cfg(windows)]
            UiRequest::WidgetsArrange => self.arrange_widgets(),
            #[cfg(windows)]
            UiRequest::WidgetsOpenFolder => self.open_widgets_folder(),
            // The widgets are drawn with Windows' own 2D drawing.
            #[cfg(not(windows))]
            UiRequest::WidgetsState
            | UiRequest::WidgetsAdd { .. }
            | UiRequest::WidgetsChange { .. }
            | UiRequest::WidgetSwap { .. }
            | UiRequest::WidgetDuplicate { .. }
            | UiRequest::WidgetMove { .. }
            | UiRequest::WidgetLayoutSave { .. }
            | UiRequest::WidgetLayoutLoad { .. }
            | UiRequest::WidgetLayoutRemove { .. }
            | UiRequest::WidgetChange { .. }
            | UiRequest::WidgetRemove { .. }
            | UiRequest::WidgetsArrange
            | UiRequest::WidgetsOpenFolder => {}
            UiRequest::OpenDisplaySettings => {
                #[cfg(windows)]
                let res = Command::new("explorer.exe")
                    .arg("ms-settings:display")
                    .spawn()
                    .map(drop)
                    .map_err(|e| e.to_string());
                #[cfg(target_os = "linux")]
                let res = crate::linux::open::open_display_settings();
                if let Err(err) = res {
                    tracing::warn!("could not open the display settings: {err}");
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: self.tr_ui_fmt(
                            "toast.displaySettingsFailed",
                            "Could not open the display settings: {error}",
                            &[("error", err.as_str())],
                        ),
                    }));
                }
            }
            UiRequest::OpenColorSettings => {
                #[cfg(windows)]
                if let Err(err) = Command::new("explorer.exe")
                    .arg("ms-settings:colors")
                    .spawn()
                {
                    tracing::warn!("could not open the color settings: {err}");
                }
            }
            UiRequest::OpenLogsFolder => {
                let dir = crate::logs_dir();
                let _ = std::fs::create_dir_all(&dir);
                #[cfg(windows)]
                let _ = Command::new("explorer.exe").arg(&dir).spawn();
                #[cfg(target_os = "linux")]
                if let Err(err) = crate::linux::open::show_in_folder(&dir) {
                    tracing::warn!("could not open the folder: {err}");
                }
            }
            UiRequest::OpenFolder { path } => {
                if let Some(dir) = resolve_existing_dir(&path) {
                    #[cfg(windows)]
                    let _ = Command::new("explorer.exe").arg(dir).spawn();
                    #[cfg(target_os = "linux")]
                    if let Err(err) = crate::linux::open::show_in_folder(&dir) {
                        tracing::warn!("could not open the folder: {err}");
                    }
                } else {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: self.tr_ui_fmt(
                            "toast.folderNotFound",
                            "Folder not found: {path}",
                            &[("path", path.as_str())],
                        ),
                    }));
                }
            }
        }
    }

    fn sync_global_hotkeys(&mut self) {
        if self.settings.global_hotkeys_enabled {
            if self.hotkeys.is_none() {
                self.hotkeys = GlobalHotkeys::register_default().ok();
            }
        } else {
            self.hotkeys = None;
        }
        #[cfg(windows)]
        if let Some(hotkeys) = self.hotkeys.as_mut() {
            hotkeys.set_replay(self.settings.has_play_limits());
        }
        #[cfg(windows)]
        for keys in self.sync_shortcuts() {
            tracing::debug!("global hotkey {keys} already in use by another app; skipping");
        }
    }

    /// Takes the user's own shortcuts anew and returns those another program has.
    #[cfg(windows)]
    fn sync_shortcuts(&mut self) -> Vec<String> {
        let keys: Vec<String> = self
            .settings
            .shortcuts
            .iter()
            .map(|s| s.keys.clone())
            .collect();
        self.hotkeys
            .as_mut()
            .map_or_else(Vec::new, |hotkeys| hotkeys.set_custom(&keys))
    }

    /// Does what the user's shortcut at `at` is for.
    #[cfg(windows)]
    fn run_shortcut(&mut self, at: usize) {
        let Some(keys) = self.hotkeys.as_ref().and_then(|h| h.custom_keys(at)) else {
            return;
        };
        let Some(shortcut) = self.settings.shortcuts.iter().find(|s| s.keys == keys) else {
            return;
        };
        let shortcut = shortcut.clone();
        match shortcut.playlist_id.as_deref() {
            Some(frame_scene::SHORTCUT_PAUSE) => return self.handle_tray(TrayCommand::TogglePause),
            Some(frame_scene::SHORTCUT_MUTE) => return self.handle_tray(TrayCommand::ToggleMute),
            _ => {}
        }
        // Cloned and spanned displays always show one wallpaper.
        let per_monitor = self
            .settings
            .display_mode
            .eq_ignore_ascii_case("per_monitor");
        let display = shortcut.monitor.filter(|_| per_monitor);
        if let Some(ref display) = display
            && !connected_monitors().contains(display)
        {
            return;
        }
        match (shortcut.playlist_id, display) {
            (None, None) => self.advance_playlist(),
            (None, Some(display)) => {
                self.restart_rotation(&display);
                self.advance_playlist_for_targets(&[display], true);
            }
            (Some(id), None) => {
                self.show_playlist((id != MONITOR_PLAYLIST_ALL).then_some(id));
            }
            (Some(id), Some(display)) => {
                let interval_minutes = self
                    .settings
                    .monitor_playlists
                    .get(&display)
                    .and_then(|c| c.interval_minutes);
                self.settings.set_monitor_playlist(
                    display.clone(),
                    frame_scene::MonitorPlaylistConfig {
                        playlist_id: Some(id),
                        interval_minutes,
                    },
                );
                self.play_on(display);
            }
        }
    }

    /// Shows the first wallpaper of the list that `display` was just given.
    fn play_on(&mut self, display: String) {
        self.save_settings();
        self.restart_rotation(&display);
        // One before the first, so that the list starts at its beginning.
        self.playlist_cursors.insert(display.clone(), usize::MAX);
        self.advance_playlist_for_targets(&[display], true);
        self.push_state_to_ui(None);
    }

    fn sync_library_overrides(&mut self) {
        for item in &mut self.library {
            let p = std::path::Path::new(&item.path);
            item.overrides = self.settings.property_overrides_for_path(p);
            let audio_ov = self.settings.audio_override_for_path(p);
            item.audio_muted = audio_ov.muted;
            item.audio_volume = audio_ov.volume;
            item.music_name = audio_ov
                .music_path
                .as_deref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned());
            let disp = self.settings.display_override_for_path(p);
            item.alignment = disp.alignment;
            item.playback_speed = disp.playback_speed;
            item.saturation = disp.saturation;
            item.hue = disp.hue;
            item.brightness = disp.brightness;
            item.contrast = disp.contrast;
            item.gamma = disp.gamma;
            item.flip_x = disp.flip_x;
            item.flip_y = disp.flip_y;
            item.position_x = disp.position_x;
            item.position_y = disp.position_y;
            item.zoom = disp.zoom;
            item.stop_after = crate::ipc::stop_after_to_ui(disp.stop_after);
        }
    }

    /// Saves `path` as the wallpaper of `monitor_key`, keeping what the other monitors show.
    fn assign_wallpaper(&mut self, monitor_key: &str, path: PathBuf) {
        record_assignment(&mut self.settings, monitor_key, path, &connected_monitors());
    }

    /// Starts the rotation interval of `target` again after a wallpaper was chosen for it.
    fn restart_rotation(&mut self, target: &str) {
        if target == "default" {
            self.playlist_last_cycles.clear();
        } else {
            self.playlist_last_cycles
                .insert(target.to_string(), Instant::now());
        }
    }

    /// Switches to the playlist of the time of day when its time has come (#318). Displays with a
    /// playlist of their own keep it.
    fn follow_time_of_day(&mut self) {
        // Without the library there is nothing to show yet.
        if !self.settings.day_playlists.enabled || self.library.is_empty() {
            return;
        }
        let (day, minute) = local_day_and_minute();
        let Some(id) = self.settings.day_playlists.take_due(day, minute) else {
            return;
        };
        let favorites = id == frame_scene::PLAYLIST_FAVORITES;
        let list = (!favorites && id != MONITOR_PLAYLIST_ALL).then_some(id);
        let has_any = match list.as_deref() {
            Some(id) => {
                let source = EffectivePlaylistSource::Named(id);
                !pool_indices_for_source(&self.library, &self.settings, source).is_empty()
            }
            None => !favorites || self.library.iter().any(|w| w.is_favorite),
        };
        // A stopped wallpaper stays stopped, and an empty list would only end the one that plays.
        if self.settings.wallpapers_stopped || !has_any {
            self.save_settings();
            return;
        }
        if list.is_none() {
            self.settings.playlist_favorites_only = favorites;
        }
        self.show_playlist(list);
    }

    /// Moves the displays on whose own rotation interval has passed (#78).
    fn rotate_due_displays(&mut self) {
        let now = Instant::now();
        if now < self.rotation_check {
            return;
        }
        self.rotation_check = now + ROTATION_CHECK_INTERVAL;
        self.follow_time_of_day();
        let settings = &self.settings;
        // A stopped wallpaper must not come back when a playlist timer runs out.
        if settings.wallpapers_stopped {
            self.playlist_last_cycles.clear();
            return;
        }
        if settings.oled_care.enabled {
            self.change_worn_displays(now);
        }
        let settings = &self.settings;
        if settings.playlist_interval_minutes == 0
            && !settings
                .monitor_playlists
                .values()
                .any(|c| c.interval_minutes.is_some_and(|m| m > 0))
        {
            self.playlist_last_cycles.clear();
            return;
        }
        let connected = enumerate_monitors()
            .ok()
            .map(|ms| ms.into_iter().map(|m| m.device_name).collect());
        let targets = rotation_targets(settings, connected.as_ref());
        // A display that starts to rotate, or comes back, waits a whole interval.
        self.playlist_last_cycles
            .retain(|key, _| targets.contains(key));
        let mut due_targets: Vec<String> = Vec::new();
        for target in targets {
            let mins = effective_monitor_interval_minutes(settings, &target);
            if mins == 0 {
                continue;
            }
            let last = self
                .playlist_last_cycles
                .entry(target.clone())
                .or_insert(now);
            if rotation_due(mins, now.saturating_duration_since(*last)) {
                *last = now;
                due_targets.push(target);
            } else {
                let due = *last + Duration::from_secs(u64::from(mins) * 60);
                self.rotation_check = self.rotation_check.min(due);
            }
        }
        if !due_targets.is_empty() {
            self.advance_playlist_for_targets(&due_targets, false);
        }
    }

    /// Moves on the OLED displays that showed one wallpaper for the longest time allowed.
    fn change_worn_displays(&mut self, now: Instant) {
        if self.library.is_empty() {
            return;
        }
        let connected = enumerate_monitors()
            .ok()
            .map(|ms| ms.into_iter().map(|m| m.device_name).collect());
        let showing = shown_on_oled(&self.settings, connected.as_ref());
        // The clock of the system, because `Instant` starts again with the computer.
        let unix_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let before = self.settings.oled_care.shown.clone();
        let due = self.settings.oled_care.note_shown(&showing, unix_now);
        if self.settings.oled_care.shown != before {
            self.save_settings();
        }
        for target in &due {
            self.playlist_last_cycles.insert(target.clone(), now);
        }
        self.advance_playlist_for_targets(&due, false);
    }

    /// Removes every assignment of the wallpaper with the normalized path `norm`.
    fn unassign_wallpaper(&mut self, norm: &str) {
        self.settings
            .monitors
            .retain(|_, m| normalize_wallpaper_key(&m.wallpaper_path) != norm);
        self.settings
            .other_monitors
            .take_if(|m| normalize_wallpaper_key(&m.wallpaper_path) == norm);
    }

    /// Removes a wallpaper that left the library from the assignments, favorites and playlists.
    fn forget_wallpaper(&mut self, norm: &str) {
        self.settings.favorites.retain(|k| k != norm);
        let settings = &mut self.settings;
        for list in settings
            .playlists
            .iter_mut()
            .chain(&mut settings.library_folders)
        {
            list.items.retain(|k| k != norm);
        }
        self.unassign_wallpaper(norm);
    }

    fn set_playlist_interval(&mut self, mins: u32) {
        let mins = mins.min(1440);
        // Saving the form resends the interval; only a change restarts it.
        if mins != self.settings.playlist_interval_minutes {
            let own = &self.settings.monitor_playlists;
            self.playlist_last_cycles
                .retain(|key, _| own.get(key).is_some_and(|c| c.interval_minutes.is_some()));
        }
        self.settings.playlist_interval_minutes = mins;
    }

    /// The [`rotation_targets`] of the displays attached now.
    fn current_rotation_targets(&self) -> Vec<String> {
        let connected = enumerate_monitors()
            .ok()
            .map(|ms| ms.into_iter().map(|m| m.device_name).collect());
        rotation_targets(&self.settings, connected.as_ref())
    }

    /// Moves every rotating display on to its next wallpaper (see [`rotation_targets`]).
    fn advance_playlist(&mut self) {
        let targets = self.current_rotation_targets();
        let now = Instant::now();
        for t in &targets {
            self.playlist_last_cycles.insert(t.clone(), now);
        }
        let picks = self.next_by_hand(&targets, false);
        self.show_wallpapers(&picks);
    }

    /// Switches the rotation to the playlist after the current one, then back to all wallpapers,
    /// and shows its first wallpaper (#120). Displays with their own playlist keep it.
    fn next_playlist(&mut self) {
        let ids: Vec<&str> = filled_playlists(&self.settings)
            .map(|p| p.id.as_str())
            .collect();
        if ids.is_empty() {
            return;
        }
        let next = next_playlist_id(self.settings.active_playlist_id.as_deref(), &ids);
        self.show_playlist(next);
    }

    /// Makes `next` the playlist of the displays without one of their own (`None` for all
    /// wallpapers) and shows its first wallpaper.
    fn show_playlist(&mut self, next: Option<String>) {
        self.settings.active_playlist_id = next.clone();
        self.save_settings();

        let connected = enumerate_monitors()
            .ok()
            .map(|ms| ms.into_iter().map(|m| m.device_name).collect());
        let targets: Vec<String> = rotation_targets(&self.settings, connected.as_ref())
            .into_iter()
            .filter(|t| {
                self.settings
                    .monitor_playlists
                    .get(t)
                    .is_none_or(|cfg| cfg.playlist_id.is_none())
            })
            .collect();
        let now = Instant::now();
        for t in &targets {
            self.playlist_last_cycles.insert(t.clone(), now);
            // One before the first, so that the new list starts at its beginning.
            self.playlist_cursors.insert(t.clone(), usize::MAX);
        }
        self.advance_playlist_for_targets(&targets, false);

        let name = next
            .and_then(|id| self.settings.wallpaper_list(&id))
            .map_or_else(
                || {
                    if self.settings.playlist_favorites_only {
                        self.tr_ui("nav.favorites", "Favorites")
                    } else {
                        self.tr_ui("settings.playlists.allWallpapers", "All Wallpapers")
                    }
                },
                |p| p.name.clone(),
            );
        self.push_state_to_ui(Some(UiToast {
            kind: "info".into(),
            message: self.tr_ui_fmt("toast.playlistNow", "Playlist: {name}", &[("name", &name)]),
        }));
    }

    /// Moves each display in `targets` to the next wallpaper from its own effective playlist and
    /// shows it.
    fn advance_playlist_for_targets(&mut self, targets: &[String], manual_single: bool) {
        if targets.is_empty() || self.library.is_empty() {
            return;
        }
        // "Next wallpaper" moves on from what was there before the trial.
        self.end_trial();
        let picks = self.choose_next_wallpapers(targets, manual_single, manual_single);
        self.show_wallpapers(&picks);
    }

    /// The next wallpapers for somebody who pressed "next": from the whole library when the chosen
    /// playlist has none to show, as a button that does nothing looks broken.
    fn next_by_hand(
        &mut self,
        targets: &[String],
        manual_single: bool,
    ) -> Vec<(String, PathBuf, String)> {
        if targets.is_empty() || self.library.is_empty() {
            return Vec::new();
        }
        // It moves on from what was there before the trial.
        self.end_trial();
        self.choose_next_wallpapers(targets, manual_single, true)
    }

    /// Assigns each display in `targets` the next wallpaper from its own effective playlist (#78),
    /// saves that, and returns display, path and title of each. Displays sharing the same playlist
    /// still rotate independently and avoid showing duplicates across monitors whenever the pool
    /// has enough wallpapers.
    fn choose_next_wallpapers(
        &mut self,
        targets: &[String],
        manual_single: bool,
        or_any: bool,
    ) -> Vec<(String, PathBuf, String)> {
        // Track currently displayed wallpaper keys across monitors so independent displays sharing
        // the same playlist prefer distinct wallpapers whenever possible.
        let mut occupied_by_monitor: BTreeMap<String, String> = self
            .settings
            .monitors
            .iter()
            .map(|(k, a)| (k.clone(), normalize_wallpaper_key(&a.wallpaper_path)))
            .collect();

        let mut picks: Vec<(String, PathBuf, String)> = Vec::new();
        for target in targets {
            let source = effective_monitor_playlist(&self.settings, target);
            if source == EffectivePlaylistSource::Off {
                if manual_single {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "toast.displayPlaylistOff",
                            "Playlist rotation is set to Off for this display",
                        ),
                    }));
                }
                continue;
            }
            let mut pool_indices = pool_indices_for_source(&self.library, &self.settings, source);
            let mut list = match source {
                EffectivePlaylistSource::Named(id) => id.to_string(),
                _ if self.settings.playlist_favorites_only => PLAYLIST_FAVORITES.to_string(),
                _ => WHOLE_LIBRARY.to_string(),
            };
            if pool_indices.is_empty() && or_any {
                list = WHOLE_LIBRARY.to_string();
                pool_indices = (0..self.library.len()).collect();
            }
            if pool_indices.is_empty() {
                continue;
            }
            let keys: Vec<&str> = pool_indices
                .iter()
                .map(|&i| self.library[i].norm_key.as_str())
                .collect();

            let current = self
                .settings
                .assignment_for_monitor(target)
                .map(|a| a.wallpaper_path.as_path())
                .or_else(|| self.supervisor.active_path())
                .map(normalize_wallpaper_key)
                .unwrap_or_default();

            let other_keys: BTreeSet<&str> = occupied_by_monitor
                .iter()
                .filter(|(k, _)| k.as_str() != target.as_str())
                .map(|(_, v)| v.as_str())
                .collect();
            let used: Vec<usize> = keys
                .iter()
                .enumerate()
                .filter_map(|(pos, k)| other_keys.contains(k).then_some(pos))
                .collect();

            let pos = if self.settings.playlist_shuffle {
                self.shuffle_nonce = self.shuffle_nonce.wrapping_add(1);
                let ticks_100ns = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1u64, |d| (d.as_nanos() / 100) as u64);
                let random = shuffle_start_index(ticks_100ns, self.shuffle_nonce);
                self.shuffle_rounds
                    .pick(&list, &keys, random, &current, &used)
            } else {
                let cursor = self.playlist_cursors.get(target).copied();
                let start = ordered_start_index(cursor, &keys, &current);
                pick_next(&keys, start, &current, &used)
            };
            let Some(pos) = pos else {
                continue;
            };
            if !self.settings.playlist_shuffle {
                self.playlist_cursors.insert(target.clone(), pos);
            }
            let item = &self.library[pool_indices[pos]];
            occupied_by_monitor.insert(target.clone(), item.norm_key.clone());
            picks.push((
                target.clone(),
                PathBuf::from(&item.path),
                item.title.clone(),
            ));
        }
        if !picks.is_empty() {
            for (target, path, _) in &picks {
                self.assign_wallpaper(target, path.clone());
            }
            if self.settings.playlist_shuffle {
                let settings = &self.settings;
                self.shuffle_rounds.save(|list| {
                    list == PLAYLIST_FAVORITES || settings.wallpaper_list(list).is_some()
                });
            }
            self.save_settings();
        }
        picks
    }

    fn show_wallpapers(&mut self, picks: &[(String, PathBuf, String)]) {
        let mut switched: Vec<&str> = Vec::new();
        for (target, path, title) in picks {
            match self.supervisor.apply_on_monitor(
                target,
                path.clone(),
                Some(title.clone()),
                &self.settings,
            ) {
                Ok(()) => switched.push(title),
                Err(err) => tracing::warn!("rotation on {target} failed: {err}"),
            }
        }
        if !switched.is_empty() {
            self.sync_tray_tooltip();
            self.push_state_to_ui(Some(UiToast {
                kind: "info".into(),
                message: self.tr_ui_fmt(
                    "toast.switchingTo",
                    "Switching to {title}…",
                    &[("title", &switched.join(", "))],
                ),
            }));
        }
    }
}

/// `true` for the single files that can be imported (archives are unpacked instead).
fn is_importable_file(path: &std::path::Path) -> bool {
    let lower = |part: Option<&std::ffi::OsStr>| {
        part.map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let name = lower(path.file_name());
    let ext = lower(path.extension());
    matches!(
        name.as_str(),
        "project.json" | "livelyinfo.json" | "scene.json"
    ) || name.ends_with(".model3.json")
        || frame_scene::VIDEO_EXTENSIONS.contains(&ext.as_str())
        || matches!(
            ext.as_str(),
            "gif" | "png" | "jpg" | "jpeg" | "webp" | "bmp" | "html" | "htm" | "exe" | "pkg"
        )
}

/// The releases that point out the Widgets tab: 3.7.0 and its fixes.
#[cfg(any(windows, test))]
fn is_widgets_release(version: &str) -> bool {
    version.starts_with("3.7.")
}

/// The day, as [`frame_scene::day_number`] counts, and the minutes since midnight, local time.
fn local_day_and_minute() -> (i64, u32) {
    #[cfg(windows)]
    {
        // SAFETY: only fills the structure it returns.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let day = frame_scene::day_number(t.wYear.into(), t.wMonth.into(), t.wDay.into());
        (day, u32::from(t.wHour) * 60 + u32::from(t.wMinute))
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(t) = gtk::glib::DateTime::now_local() else {
            return (0, 0);
        };
        let day =
            frame_scene::day_number(t.year().into(), t.month().into(), t.day_of_month().into());
        (day, (t.hour() * 60 + t.minute()).unsigned_abs())
    }
}

/// `true` once a whole rotation interval has passed (`0` minutes = rotation off).
fn rotation_due(interval_mins: u32, since_choice: Duration) -> bool {
    interval_mins > 0 && since_choice >= Duration::from_secs(u64::from(interval_mins) * 60)
}

/// Records a chosen wallpaper. After Stop nothing shows, so what is chosen then is all that
/// comes back on the next start.
fn record_assignment(
    settings: &mut AppSettings,
    monitor_key: &str,
    path: PathBuf,
    connected: &BTreeSet<String>,
) {
    if std::mem::take(&mut settings.wallpapers_stopped) {
        settings.monitors.clear();
        settings.other_monitors = None;
    }
    settings.assign_wallpaper(monitor_key, path, connected);
}

/// The playlists that have something to show.
fn filled_playlists(settings: &AppSettings) -> impl Iterator<Item = &frame_scene::NamedPlaylist> {
    settings.playlists.iter().filter(|p| !p.items.is_empty())
}

/// What follows `current` among `ids`: each playlist in turn, then `None` for all wallpapers.
fn next_playlist_id(current: Option<&str>, ids: &[&str]) -> Option<String> {
    match current.and_then(|c| ids.iter().position(|id| *id == c)) {
        Some(at) => ids.get(at + 1),
        None => ids.first(),
    }
    .map(|id| (*id).to_string())
}

/// Effective playlist rotation source resolved for one display (#78).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EffectivePlaylistSource<'a> {
    /// Playlist rotation explicitly disabled for this display.
    Off,
    /// Rotate across all library items (or favorites only when `playlist_favorites_only` is set).
    AllOrFavorites,
    /// Rotate strictly from the named playlist with this ID.
    Named(&'a str),
}

fn effective_monitor_playlist<'a>(
    settings: &'a AppSettings,
    target: &str,
) -> EffectivePlaylistSource<'a> {
    if let Some(cfg) = settings.monitor_playlists.get(target)
        && let Some(pid) = cfg.playlist_id.as_deref()
    {
        if pid == MONITOR_PLAYLIST_OFF {
            return EffectivePlaylistSource::Off;
        }
        if pid == MONITOR_PLAYLIST_ALL {
            return EffectivePlaylistSource::AllOrFavorites;
        }
        if settings.wallpaper_list(pid).is_some() {
            return EffectivePlaylistSource::Named(pid);
        }
    }
    if let Some(global_id) = settings.active_playlist_id.as_deref()
        && settings.wallpaper_list(global_id).is_some()
    {
        return EffectivePlaylistSource::Named(global_id);
    }
    EffectivePlaylistSource::AllOrFavorites
}

fn effective_monitor_interval_minutes(settings: &AppSettings, target: &str) -> u32 {
    if effective_monitor_playlist(settings, target) == EffectivePlaylistSource::Off {
        return 0;
    }
    settings
        .monitor_playlists
        .get(target)
        .and_then(|c| c.interval_minutes)
        .unwrap_or(settings.playlist_interval_minutes)
}

/// Where the wallpapers of a list are in the library, in the order of the list, which the user can
/// change.
fn in_list_order<'a>(library: impl Iterator<Item = &'a str>, items: &[String]) -> Vec<usize> {
    let places: std::collections::HashMap<&str, usize> =
        library.enumerate().map(|(idx, key)| (key, idx)).collect();
    items
        .iter()
        .filter_map(|key| places.get(key.as_str()).copied())
        .collect()
}

fn pool_indices_for_source(
    library: &[UiWallpaperItem],
    settings: &AppSettings,
    source: EffectivePlaylistSource<'_>,
) -> Vec<usize> {
    match source {
        EffectivePlaylistSource::Off => Vec::new(),
        EffectivePlaylistSource::Named(id) => {
            let Some(list) = settings.wallpaper_list(id) else {
                return Vec::new();
            };
            in_list_order(library.iter().map(|w| w.norm_key.as_str()), &list.items)
        }
        EffectivePlaylistSource::AllOrFavorites => library
            .iter()
            .enumerate()
            .filter_map(|(idx, w)| {
                (!settings.playlist_favorites_only || w.is_favorite).then_some(idx)
            })
            .collect(),
    }
}

/// Monitor keys a playlist rotation advances, each with its own wallpaper.
///
/// With independent per-display assignments or per-display playlists this is every assigned or
/// playlist-configured connected display, so rotating never links displays the user set up
/// separately. `connected` limits it to attached displays (`None` when they could not be
/// enumerated); detached ones keep their saved assignment.
fn rotation_targets(settings: &AppSettings, connected: Option<&BTreeSet<String>>) -> Vec<String> {
    let default_mon = settings.resolved_default_monitor();
    let has_per_display_playlists = settings.monitor_playlists.keys().any(|k| k != "default");
    // The user put one wallpaper on all displays; rotating only the default one would split it.
    if settings.monitors.keys().eq(["default"])
        && !(has_per_display_playlists && settings.display_mode.eq_ignore_ascii_case("per_monitor"))
    {
        return vec!["default".to_string()];
    }
    if !settings.display_mode.eq_ignore_ascii_case("per_monitor") {
        return vec![default_mon.to_string()];
    }
    let mut keys: BTreeSet<&String> = BTreeSet::new();
    if default_mon == "default" {
        keys.extend(settings.monitors.keys().filter(|k| *k != "default"));
        // Monitors without an entry of their own that still show the former all-displays
        // wallpaper.
        if settings.other_monitors.is_some() && !settings.monitors.contains_key("default") {
            keys.extend(connected.into_iter().flatten());
        }
    } else if has_per_display_playlists {
        // The default display is only where a wallpaper goes that names no display; the other
        // displays still follow the playlists they were given.
        keys.insert(&settings.default_monitor);
    } else {
        return vec![default_mon.to_string()];
    }
    for k in settings
        .monitor_playlists
        .keys()
        .filter(|k| *k != "default")
    {
        keys.insert(k);
    }
    if has_per_display_playlists
        && (settings.monitors.is_empty() || settings.monitors.contains_key("default"))
        && let Some(conn) = connected
    {
        for k in conn {
            keys.insert(k);
        }
    }
    if keys.is_empty() {
        return vec!["default".to_string()];
    }
    keys.into_iter()
        .filter(|k| connected.is_none_or(|c| c.contains(*k)))
        .cloned()
        .collect()
}

/// The displays OLED care looks after, each with the normalized key of its wallpaper. Unlike
/// [`rotation_targets`] these are all displays with a wallpaper, also beside a default display.
/// Those whose rotation is set to Off keep theirs.
fn shown_on_oled(
    settings: &AppSettings,
    connected: Option<&BTreeSet<String>>,
) -> Vec<(String, String)> {
    let shared = rotation_targets(settings, connected);
    let excluded = &settings.oled_care.excluded_displays;
    let targets = match connected {
        Some(connected)
            if settings.display_mode.eq_ignore_ascii_case("per_monitor")
                && shared != ["default"] =>
        {
            connected.difference(excluded).cloned().collect()
        }
        // One wallpaper on every display: it changes unless none of them is OLED.
        Some(connected) if connected.is_subset(excluded) => Vec::new(),
        _ => shared,
    };
    targets
        .into_iter()
        .filter(|t| effective_monitor_playlist(settings, t) != EffectivePlaylistSource::Off)
        .filter_map(|t| {
            let wallpaper = &settings.assignment_for_monitor(&t)?.wallpaper_path;
            let key = normalize_wallpaper_key(wallpaper);
            Some((t, key))
        })
        .collect()
}

/// Where the search for the next wallpaper of an ordered list begins: after the last pick, or,
/// without one (as after a start), after what is shown.
fn ordered_start_index(cursor: Option<usize>, keys: &[&str], current: &str) -> usize {
    cursor.map_or_else(
        || {
            keys.iter()
                .position(|k| *k == current)
                .map_or(0, |at| at + 1)
        },
        |c| c.wrapping_add(1),
    )
}

/// First pool index from `start` (wrapping) that is neither `current` nor already `used` by another
/// display in this rotation, relaxing those rules in turn when the pool is too small.
pub(crate) fn pick_next(
    keys: &[&str],
    start: usize,
    current: &str,
    used: &[usize],
) -> Option<usize> {
    let order = || (0..keys.len()).map(|i| (start % keys.len() + i) % keys.len());
    order()
        .find(|i| keys[*i] != current && !used.contains(i))
        .or_else(|| order().find(|i| keys[*i] != current))
        .or_else(|| order().next())
}

/// Mixes 100-nanosecond timestamp ticks and a monotonic counter via SplitMix64 so Windows
/// `FILETIME` 100 ns granularity never collapses `start % pool.len()` onto a tiny subset of slots.
fn shuffle_start_index(ticks_100ns: u64, nonce: u64) -> usize {
    let mut z = ticks_100ns.wrapping_add(nonce.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (z ^ (z >> 31)) as usize
}

/// The one message to show: a change that was not saved matters more than "done".
fn toast_with_save_error(toast: Option<UiToast>, save_error: Option<String>) -> Option<UiToast> {
    match (toast, save_error) {
        (Some(toast), Some(_)) if toast.kind == "error" => Some(toast),
        (_, Some(message)) => Some(UiToast {
            kind: "error".into(),
            message,
        }),
        (toast, None) => toast,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wallpaper_is_downloaded_once_at_a_time() {
        let mut running = BTreeMap::new();
        assert!(start_download(&mut running, "wh-1", false));
        assert!(!start_download(&mut running, "wh-1", true));
        assert!(!start_download(&mut running, "wh-1", false));
        assert!(start_download(&mut running, "wh-2", false));
        assert_eq!(running.remove("wh-1"), Some(true));
        assert!(start_download(&mut running, "wh-1", false));
    }

    #[test]
    fn a_failed_save_is_shown_instead_of_done() {
        let toast = |kind: &str, message: &str| {
            Some(UiToast {
                kind: kind.into(),
                message: message.into(),
            })
        };
        let shown = |t: Option<UiToast>, err: Option<&str>| {
            toast_with_save_error(t, err.map(String::from)).map(|t| (t.kind, t.message))
        };
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(shown(None, None), None);
        assert_eq!(shown(toast("ok", "Imported"), None), pair("ok", "Imported"));
        assert_eq!(
            shown(toast("ok", "Imported"), Some("disk full")),
            pair("error", "disk full")
        );
        assert_eq!(shown(None, Some("disk full")), pair("error", "disk full"));
        assert_eq!(
            shown(toast("error", "Delete failed"), Some("disk full")),
            pair("error", "Delete failed")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn locale_variables_pick_a_supported_language() {
        let of = |pairs: &'static [(&str, &str)]| {
            language_from_locale(|n| pairs.iter().find(|p| p.0 == n).map(|p| p.1.to_string()))
        };
        assert_eq!(of(&[("LANG", "tr_TR.UTF-8")]), "tr");
        assert_eq!(of(&[("LANG", "fa_IR.UTF-8")]), "fa");
        assert_eq!(of(&[("LANG", "ru_RU.UTF-8")]), "ru");
        assert_eq!(of(&[("LANG", "fr_FR.UTF-8")]), "fr");
        assert_eq!(of(&[("LANG", "fr_CH.UTF-8")]), "fr");
        assert_eq!(of(&[("LANG", "pt_BR.UTF-8")]), "pt-BR");
        assert_eq!(
            of(&[("LANG", "en_US.UTF-8"), ("LANGUAGE", "de:zh_CN")]),
            "zh-CN"
        );
        assert_eq!(of(&[("LC_ALL", "C"), ("LANGUAGE", "tr")]), "en");
        assert_eq!(of(&[("LANG", "it_IT.UTF-8")]), "en");
        assert_eq!(of(&[("LANG", "zh_TW.UTF-8")]), "zh-TW");
    }

    #[cfg(windows)]
    #[test]
    fn windows_ui_language_detection_uses_supported_languages_and_falls_back_to_english() {
        assert_eq!(language_from_windows_lang_id(0x0804), "zh-CN"); // Chinese (PRC)
        assert_eq!(language_from_windows_lang_id(0x0404), "zh-TW"); // Chinese (Taiwan)
        assert_eq!(language_from_windows_lang_id(0x0c04), "zh-TW"); // Chinese (Hong Kong)
        assert_eq!(language_from_windows_lang_id(0x041f), "tr"); // Turkish (Turkey)
        assert_eq!(language_from_windows_lang_id(0x0c0a), "es"); // Spanish (Spain)
        assert_eq!(language_from_windows_lang_id(0x240a), "es"); // Spanish (Colombia)
        assert_eq!(language_from_windows_lang_id(0x080a), "es"); // Spanish (Mexico)
        assert_eq!(language_from_windows_lang_id(0x0416), "pt-BR"); // Portuguese (Brazil)
        assert_eq!(language_from_windows_lang_id(0x0429), "fa"); // Persian (Iran)
        assert_eq!(language_from_windows_lang_id(0x040c), "fr"); // French (France)
        assert_eq!(language_from_windows_lang_id(0x100c), "fr"); // French (Switzerland)
        assert_eq!(language_from_windows_lang_id(0x0c0c), "fr"); // French (Canada)
        assert_eq!(language_from_windows_lang_id(0x0419), "ru"); // Russian (Russia)
        assert_eq!(language_from_windows_lang_id(0x0409), "en"); // English (US)
        assert_eq!(language_from_windows_lang_id(0x0411), "en"); // Japanese
    }

    #[test]
    fn ui_browser_args_stay_under_webview2_length_limit() {
        assert!(
            UI_BROWSER_ARGS.len() < 520,
            "UI_BROWSER_ARGS length {} risks WebView2 0x80070490",
            UI_BROWSER_ARGS.len()
        );
    }

    const D1: &str = r"\\.\DISPLAY1";
    const D2: &str = r"\\.\DISPLAY2";

    fn settings(mode: &str, default_monitor: &str, assigned: &[&str]) -> AppSettings {
        let mut s = AppSettings {
            display_mode: mode.to_string(),
            default_monitor: default_monitor.to_string(),
            ..AppSettings::default()
        };
        for key in assigned {
            s.set_monitor_wallpaper(*key, PathBuf::from("wallpaper"));
        }
        s
    }

    #[test]
    fn rotation_advances_each_assigned_connected_display() {
        let both: BTreeSet<String> = [D1, D2].map(String::from).into();
        let only_first: BTreeSet<String> = [D1.to_string()].into();
        let s = settings("per_monitor", "default", &[D1, D2]);
        assert_eq!(rotation_targets(&s, Some(&both)), [D1, D2]);
        assert_eq!(rotation_targets(&s, None), [D1, D2]);
        assert_eq!(rotation_targets(&s, Some(&only_first)), [D1]);
        // No assigned display attached: leave the assignments alone instead of using "default".
        let s = settings("per_monitor", "default", &[D2]);
        assert!(rotation_targets(&s, Some(&only_first)).is_empty());
    }

    #[test]
    fn rotation_keeps_single_target_outside_independent_displays() {
        for (mode, default_monitor, assigned, expected) in [
            ("per_monitor", "default", vec![], "default"),
            ("per_monitor", "default", vec!["default"], "default"),
            ("per_monitor", D1, vec![D1, D2], D1),
            ("clone", "default", vec!["default"], "default"),
            ("span", "default", vec!["default"], "default"),
        ] {
            let s = settings(mode, default_monitor, &assigned);
            assert_eq!(rotation_targets(&s, None), [expected]);
        }
    }

    #[test]
    fn rotation_keeps_an_all_displays_wallpaper_on_all_displays() {
        for mode in ["per_monitor", "clone"] {
            let s = settings(mode, D1, &["default"]);
            assert_eq!(rotation_targets(&s, None), ["default"]);
        }
        // No choice made yet: the default display decides.
        assert_eq!(
            rotation_targets(&settings("per_monitor", D1, &[]), None),
            [D1]
        );
    }

    #[test]
    fn rotation_includes_a_monitor_that_shows_the_former_all_displays_wallpaper() {
        let mut s = settings("per_monitor", "default", &[D1]);
        s.other_monitors = s.monitors.get(D1).cloned();
        let both: BTreeSet<String> = [D1, D2].map(String::from).into();
        assert_eq!(rotation_targets(&s, Some(&both)), [D1, D2]);
    }

    #[test]
    fn only_wallpaper_files_are_importable() {
        for name in [
            "a.MP4",
            "a.wmv",
            "a.png",
            "index.html",
            "project.json",
            "scene.pkg",
            "h.model3.json",
        ] {
            assert!(is_importable_file(std::path::Path::new(name)), "{name}");
        }
        for name in ["bad.rar", "notes.txt", "settings.json", "noextension"] {
            assert!(!is_importable_file(std::path::Path::new(name)), "{name}");
        }
    }

    #[test]
    fn rotation_is_due_only_after_a_full_interval() {
        assert!(!rotation_due(0, Duration::from_secs(3600)));
        assert!(!rotation_due(5, Duration::from_secs(299)));
        assert!(rotation_due(5, Duration::from_secs(300)));
    }

    #[test]
    fn choosing_a_wallpaper_after_stop_brings_back_only_that_one() {
        let both: BTreeSet<String> = [D1, D2].map(String::from).into();
        let mut s = settings("per_monitor", D1, &[D1, D2]);
        s.wallpapers_stopped = true;
        record_assignment(&mut s, D2, PathBuf::from("new"), &both);
        assert!(!s.wallpapers_stopped);
        assert_eq!(s.monitors.keys().collect::<Vec<_>>(), [D2]);
        // Without a Stop, the other display keeps its wallpaper.
        record_assignment(&mut s, D1, PathBuf::from("other"), &both);
        assert_eq!(s.monitors.len(), 2);
    }

    #[test]
    fn next_playlist_goes_through_each_list_and_back_to_all_wallpapers() {
        let ids = ["a", "b"];
        assert_eq!(next_playlist_id(None, &ids).as_deref(), Some("a"));
        assert_eq!(next_playlist_id(Some("a"), &ids).as_deref(), Some("b"));
        assert_eq!(next_playlist_id(Some("b"), &ids), None);
        // The active list was deleted or emptied: start over.
        assert_eq!(next_playlist_id(Some("gone"), &ids).as_deref(), Some("a"));
        assert_eq!(next_playlist_id(None, &[]), None);
    }

    #[test]
    fn pick_next_avoids_repeats_and_duplicates_until_pool_is_too_small() {
        let keys = ["a", "b", "c"];
        assert_eq!(pick_next(&keys, 0, "a", &[]), Some(1));
        assert_eq!(pick_next(&keys, 1, "a", &[1]), Some(2));
        assert_eq!(pick_next(&keys, 5, "", &[]), Some(2));
        assert_eq!(pick_next(&keys, usize::MAX, "", &[]), Some(0));
        // Two wallpapers, the only alternative is taken: a duplicate beats not rotating.
        assert_eq!(pick_next(&keys[..2], 0, "a", &[1]), Some(1));
        assert_eq!(pick_next(&keys[..1], 7, "a", &[0]), Some(0));
        assert_eq!(pick_next(&[], 0, "a", &[]), None);
    }

    #[test]
    fn an_ordered_list_goes_on_from_what_is_shown_after_a_start() {
        let keys = ["a", "b", "c"];
        let next = |shown| pick_next(&keys, ordered_start_index(None, &keys, shown), shown, &[]);
        assert_eq!(next("a"), Some(1));
        assert_eq!(next("b"), Some(2));
        assert_eq!(next("c"), Some(0));
        assert_eq!(next("not in the list"), Some(0));
        assert_eq!(ordered_start_index(Some(usize::MAX), &keys, "b"), 0);
    }

    #[test]
    fn shuffle_start_index_covers_all_buckets_even_with_100ns_windows_granularity() {
        let mut seen10 = BTreeSet::new();
        let mut seen12 = BTreeSet::new();
        // Simulate Windows `SystemTime` ticks advancing in multiples of 100 ns (here `ticks_100ns`
        // increments cleanly by 1 per step, plus a fixed timestamp with only `nonce` advancing).
        for step in 0..200u64 {
            let idx = shuffle_start_index(17_000_000_000_000, step);
            seen10.insert(idx % 10);
            seen12.insert(idx % 12);
        }
        assert_eq!(seen10.len(), 10, "all 10 playlist slots must be reachable");
        assert_eq!(seen12.len(), 12, "all 12 playlist slots must be reachable");
    }

    #[test]
    fn per_display_playlists_resolve_independently_including_off_and_all() {
        let mut s = settings("per_monitor", "default", &[D1, D2]);
        s.playlists = vec![
            frame_scene::NamedPlaylist {
                id: "pl-space".into(),
                name: "Space".into(),
                items: vec!["w1".into(), "w2".into()],
            },
            frame_scene::NamedPlaylist {
                id: "pl-nature".into(),
                name: "Nature".into(),
                items: vec!["w3".into()],
            },
        ];
        s.active_playlist_id = Some("pl-space".into());
        s.playlist_interval_minutes = 15;

        // D1 inherits global (pl-space, 15m), D2 overrides to pl-nature with 30m.
        s.set_monitor_playlist(
            D2,
            MonitorPlaylistConfig {
                playlist_id: Some("pl-nature".into()),
                interval_minutes: Some(30),
            },
        );
        assert_eq!(
            effective_monitor_playlist(&s, D1),
            EffectivePlaylistSource::Named("pl-space")
        );
        assert_eq!(effective_monitor_interval_minutes(&s, D1), 15);
        assert_eq!(
            effective_monitor_playlist(&s, D2),
            EffectivePlaylistSource::Named("pl-nature")
        );
        assert_eq!(effective_monitor_interval_minutes(&s, D2), 30);

        // Explicit Off disables auto-interval even when global interval is non-zero.
        s.set_monitor_playlist(
            D2,
            MonitorPlaylistConfig {
                playlist_id: Some(MONITOR_PLAYLIST_OFF.into()),
                interval_minutes: Some(10),
            },
        );
        assert_eq!(
            effective_monitor_playlist(&s, D2),
            EffectivePlaylistSource::Off
        );
        assert_eq!(effective_monitor_interval_minutes(&s, D2), 0);

        // Explicit All overrides global named playlist.
        s.set_monitor_playlist(
            D2,
            MonitorPlaylistConfig {
                playlist_id: Some(MONITOR_PLAYLIST_ALL.into()),
                interval_minutes: Some(0),
            },
        );
        assert_eq!(
            effective_monitor_playlist(&s, D2),
            EffectivePlaylistSource::AllOrFavorites
        );
        assert_eq!(effective_monitor_interval_minutes(&s, D2), 0);
    }

    #[test]
    fn rotation_targets_include_displays_configured_with_per_display_playlists() {
        let both: BTreeSet<String> = [D1, D2].map(String::from).into();
        let mut s = settings("per_monitor", "default", &["default"]);
        s.playlists = vec![frame_scene::NamedPlaylist {
            id: "pl-1".into(),
            name: "Chill".into(),
            items: vec!["w1".into()],
        }];
        s.set_monitor_playlist(
            D1,
            MonitorPlaylistConfig {
                playlist_id: Some("pl-1".into()),
                interval_minutes: Some(5),
            },
        );
        // Configuring D1 splits rotation across connected displays instead of collapsing to "default".
        assert_eq!(rotation_targets(&s, Some(&both)), [D1, D2]);
        // Cloned displays always show one wallpaper.
        s.display_mode = "clone".into();
        assert_eq!(rotation_targets(&s, Some(&both)), ["default"]);
    }

    #[test]
    fn oled_care_covers_every_display_with_a_wallpaper_but_the_excluded_ones() {
        let both: BTreeSet<String> = [D1, D2].map(String::from).into();
        let displays = |s: &AppSettings| -> Vec<String> {
            shown_on_oled(s, Some(&both))
                .into_iter()
                .map(|(display, _)| display)
                .collect()
        };
        // Also beside a default display, which alone would rotate.
        let mut s = settings("per_monitor", D1, &[D1, D2]);
        assert_eq!(displays(&s), [D1, D2]);
        s.oled_care.excluded_displays.insert(D1.into());
        assert_eq!(displays(&s), [D2]);
        s.set_monitor_playlist(
            D2,
            MonitorPlaylistConfig {
                playlist_id: Some(MONITOR_PLAYLIST_OFF.into()),
                interval_minutes: None,
            },
        );
        assert!(displays(&s).is_empty());

        // One wallpaper on all displays stays one.
        let mut s = settings("per_monitor", "default", &["default"]);
        s.oled_care.excluded_displays.insert(D1.into());
        assert_eq!(displays(&s), ["default"]);
        s.oled_care.excluded_displays.insert(D2.into());
        assert!(displays(&s).is_empty());

        // A display without a wallpaper is left alone.
        assert_eq!(displays(&settings("per_monitor", "default", &[D2])), [D2]);
    }

    #[test]
    fn the_widgets_tab_is_pointed_out_in_3_7_only() {
        let pointed_out =
            ["3.6.0", "3.7.0", "3.7.1", "3.8.0", "3.70.0", "4.0.0"].map(is_widgets_release);
        assert_eq!(pointed_out, [false, true, true, false, false, false]);
    }

    #[test]
    fn a_list_is_gone_through_in_its_own_order_also_when_it_is_a_folder() {
        let items = ["c", "gone", "a"].map(String::from);
        assert_eq!(in_list_order(["a", "b", "c"].into_iter(), &items), [2, 0]);

        let mut s = settings("per_monitor", "default", &[D1]);
        s.library_folders = vec![frame_scene::NamedPlaylist {
            id: "folder".into(),
            name: "Folder".into(),
            items: items.to_vec(),
        }];
        s.active_playlist_id = Some("folder".into());
        assert_eq!(
            effective_monitor_playlist(&s, D1),
            EffectivePlaylistSource::Named("folder")
        );
    }

    #[test]
    fn a_display_with_its_own_playlist_rotates_beside_the_default_display() {
        let both: BTreeSet<String> = [D1, D2].map(String::from).into();
        let mut s = settings("per_monitor", D1, &[D1, D2]);
        assert_eq!(rotation_targets(&s, Some(&both)), [D1]);
        s.set_monitor_playlist(
            D2,
            MonitorPlaylistConfig {
                playlist_id: Some(MONITOR_PLAYLIST_ALL.into()),
                interval_minutes: Some(5),
            },
        );
        assert_eq!(rotation_targets(&s, Some(&both)), [D1, D2]);
    }
}
