//! Desktop UI application controller uniting the on-demand WebView2 window,
//! native Windows system tray icon, library scanner, persistent settings, and
//! [`WallpaperSupervisor`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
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
    AppSettings, YouTubeQuality, ensure_music_wallpaper_dir, is_single_wallpaper_project_dir,
    normalize_wallpaper_key, scan_wallpaper_library,
};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::{
    DragDropEvent, MemoryUsageLevel, Rect, Theme, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

use crate::catalog::{install_catalog_wallpaper, list_free_catalog};
use crate::hotkeys::{GlobalHotkeys, HotkeyAction};
use crate::i18n::{tr_fmt, tr_or};
use crate::instance::SingleInstanceGuard;
use crate::ipc::{
    UiRequest, UiSettingsDto, UiStateSnapshot, UiToast, UiWallpaperItem, build_library_items,
    build_monitor_items, is_managed_deletable_path, resolve_existing_dir,
};
use crate::protocol::{
    PreviewRegistry, TRAY_LOGO_PNG, UI_ENTRY_URL, UI_PROTOCOL_SCHEME, serve_ui_request,
};
use crate::sources::{
    ExternalDownloadProgress, ExternalSourcePageResult, download_external_wallpaper_with_progress,
    fetch_external_source_page,
};
use crate::supervisor::WallpaperSupervisor;
use crate::updater::{
    CURRENT_VERSION, UpdateCheckResult, UpdateDownloadProgress, check_for_updates,
    download_msi_with_progress, is_portable_install, launch_detached_msi_upgrade,
};
use crate::window::{
    UiWindow, WindowSyncEvent, WindowsAccentPalette, pick_folder_dialog,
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
struct ComApartmentGuard {
    uninit: bool,
}

impl ComApartmentGuard {
    fn init_sta() -> Self {
        // SAFETY: Initializing single-threaded OLE/COM apartment on the UI thread.
        let hr = unsafe { OleInitialize(None) };
        Self { uninit: hr.is_ok() }
    }
}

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
            .with_custom_protocol(UI_PROTOCOL_SCHEME.to_string(), move |_id, req| {
                let language_guard = language.read().ok();
                let language_code = language_guard.as_ref().map_or("en", |guard| guard.as_str());
                serve_ui_request(&previews, language_code, &req)
            })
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
                            guard.push(UiRequest::ImportDroppedPaths { paths: str_paths });
                        }
                    }
                    _ => {}
                }
                true
            })
            .with_ipc_handler(
                move |req| match serde_json::from_str::<UiRequest>(req.body()) {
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
            .with_url(UI_ENTRY_URL)
            .build_as_child(&window)
            .map_err(|e| format!("failed to initialize WebView2 UI: {e}"))?;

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
    apply: bool,
    result: Result<PathBuf, String>,
}

/// Top-level `frame-ui` desktop manager controller.
pub struct UiApp {
    config: UiAppConfig,
    config_path: PathBuf,
    settings: AppSettings,
    language: Arc<RwLock<String>>,
    library: Vec<UiWallpaperItem>,
    scanned_roots: Vec<String>,
    previews: PreviewRegistry,
    supervisor: WallpaperSupervisor,
    tray: Option<SystemTrayIcon>,
    hotkeys: Option<GlobalHotkeys>,
    playlist_cursor: usize,
    shuffle_nonce: u64,
    session: Option<UiSession>,
    ipc_inbox: Arc<Mutex<Vec<UiRequest>>>,
    workshop_tx: Sender<WorkshopPageResult>,
    workshop_rx: Receiver<WorkshopPageResult>,
    external_tx: Sender<ExternalSourcePageResult>,
    external_rx: Receiver<ExternalSourcePageResult>,
    external_dl_prog_tx: Sender<ExternalDownloadProgress>,
    external_dl_prog_rx: Receiver<ExternalDownloadProgress>,
    external_dl_tx: Sender<ExternalDownloadOutcome>,
    external_dl_rx: Receiver<ExternalDownloadOutcome>,
    active_external_downloads: usize,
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
    install_update_tx: Sender<Result<PathBuf, String>>,
    install_update_rx: Receiver<Result<PathBuf, String>>,
    update_download_in_flight: bool,
    pending_update_msi: Option<PathBuf>,
    latest_update: Option<UpdateCheckResult>,
    we_installed: bool,
    watcher: WorkshopFolderWatcher,
    accent: WindowsAccentPalette,
    single_instance: Option<SingleInstanceGuard>,
    pending_auto_resume: Option<(u8, Instant)>,
    auto_resume_retries_used: u8,
    running: bool,
    // Dropped last so STA COM remains initialized until WebView2 and Win32 windows are torn down.
    _com: ComApartmentGuard,
}

fn language_from_windows_lang_id(lang_id: u16) -> &'static str {
    match lang_id & 0x03ff {
        0x0004 => "zh-CN",
        0x001f => "tr",
        _ => "en",
    }
}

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
        let mut settings = AppSettings::load_or_default(&config_path)?;
        if settings.language == "auto" {
            settings.language = detect_system_language().to_string();
            let _ = settings.save(&config_path);
        }
        // Reconcile displayed auto-start toggle with live HKCU Run + StartupApproved state
        // (read-only unless an existing Run entry points to a deleted moved/old `.exe`).
        settings.start_with_windows = crate::autostart::reconcile_autostart_on_launch();
        crate::screensaver::reconcile_on_launch(&mut settings);
        let previews = PreviewRegistry::default();
        let language = Arc::new(RwLock::new(settings.language.clone()));
        let supervisor = WallpaperSupervisor::new();
        let tray = SystemTrayIcon::new_with_ui_and_icon_and_labels(
            "frame-rust",
            Some(TRAY_LOGO_PNG),
            tray_labels_for_language(&settings.language),
        )
        .ok();
        let ipc_inbox = Arc::new(Mutex::new(Vec::new()));
        let (workshop_tx, workshop_rx) = mpsc::channel();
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
        let accent = read_windows_accent_palette();

        let auto_check_updates = settings.check_for_updates && config.max_seconds.is_none();

        let hotkeys = if settings.global_hotkeys_enabled {
            GlobalHotkeys::register_default().ok()
        } else {
            None
        };

        let mut app = Self {
            config,
            config_path,
            settings,
            language,
            library: Vec::new(),
            scanned_roots: Vec::new(),
            previews,
            supervisor,
            tray,
            hotkeys,
            playlist_cursor: 0,
            shuffle_nonce: 0,
            session: None,
            ipc_inbox,
            workshop_tx,
            workshop_rx,
            external_tx,
            external_rx,
            external_dl_prog_tx,
            external_dl_prog_rx,
            external_dl_tx,
            external_dl_rx,
            active_external_downloads: 0,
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
            pending_update_msi: None,
            latest_update: None,
            we_installed,
            watcher,
            accent,
            single_instance: None,
            pending_auto_resume: None,
            auto_resume_retries_used: 0,
            running: true,
            _com: com,
        };

        if auto_check_updates {
            let tx = app.update_tx.clone();
            std::thread::spawn(move || {
                let res = check_for_updates();
                let _ = tx.send(res);
            });
        }

        app.rescan_library();
        trim_process_working_set();

        if app.config.auto_resume {
            let had_assignments = !app.settings.monitors.is_empty();
            let resumed_ok = app.try_auto_resume();
            tracing::info!(
                start_minimized = app.config.start_minimized,
                had_assignments,
                resumed_ok,
                tray_ready = app.tray.is_some(),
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
        let started = Instant::now();
        let mut last_telemetry = Instant::now();
        let mut last_workshop_watch = Instant::now();
        let mut last_playlist_cycle = Instant::now();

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
                    if self.settings.close_to_tray && self.tray.is_some() {
                        tracing::info!("closing UI window to system tray (0 MB UI RAM)");
                        self.session = None;
                        trim_process_working_set();
                    } else {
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

            // 3. Poll system tray menu commands and global hotkeys.
            let tray_cmds = self
                .tray
                .as_mut()
                .map(SystemTrayIcon::poll_commands)
                .unwrap_or_default();
            for cmd in tray_cmds {
                self.handle_tray(cmd);
            }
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
                }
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
            while let Ok(outcome) = self.external_dl_rx.try_recv() {
                self.active_external_downloads = self.active_external_downloads.saturating_sub(1);
                let (ok, toast) = match outcome.result {
                    Ok(dir) => {
                        self.rescan_library();
                        let toast = if outcome.apply {
                            let target_mon = self.settings.resolved_default_monitor().to_string();
                            if target_mon == "default" {
                                self.settings.monitors.clear();
                            } else {
                                self.settings.monitors.remove("default");
                            }
                            self.settings
                                .set_monitor_wallpaper(target_mon.clone(), dir.clone());
                            let _ = self.settings.save(&self.config_path);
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
                            if target_mon == "default" {
                                self.settings.monitors.clear();
                            } else {
                                self.settings.monitors.remove("default");
                            }
                            self.settings
                                .set_monitor_wallpaper(target_mon.clone(), dir.clone());
                            let _ = self.settings.save(&self.config_path);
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
                let notify_toast = if let Some(ref err) = upd.error {
                    tracing::warn!("update check failed: {err}");
                    None
                } else if upd.update_available {
                    let version = upd.latest_version.as_deref().unwrap_or("new").to_string();
                    Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui_fmt(
                            "toast.updateAvailable",
                            "Update {version} is available",
                            &[("version", version.as_str())],
                        ),
                    })
                } else {
                    None
                };
                self.latest_update = Some(upd);
                if self.session.is_some() {
                    self.push_state_to_ui(notify_toast);
                }
            }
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
                    Ok(msi_path) => {
                        tracing::info!(
                            msi = %msi_path.display(),
                            "update installer verified; shutting down frame-rust for clean upgrade"
                        );
                        self.pending_update_msi = Some(msi_path);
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

            // 6. Automatic Playlist rotation when enabled in Settings.
            let cycle_mins = self.settings.playlist_interval_minutes;
            if cycle_mins > 0
                && !self.supervisor.is_paused()
                && last_playlist_cycle.elapsed() >= Duration::from_secs(u64::from(cycle_mins) * 60)
            {
                last_playlist_cycle = Instant::now();
                self.advance_playlist();
            }

            // 7. Poll background wallpaper worker liveness + periodic RAM telemetry while visible.
            if self.supervisor.poll() {
                self.sync_tray_tooltip();
                let status = self.supervisor.status(&self.settings);
                // If an auto-resumed worker fails right after Windows logon (e.g. Explorer
                // `Progman` not ready yet or transient WebView2 lock), schedule a quiet retry.
                if status.last_error.is_some()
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
                } else {
                    let err_toast = status.last_error.map(|msg| UiToast {
                        kind: "error".into(),
                        message: self.tr_ui_fmt(
                            "toast.wallpaperFailed",
                            "Wallpaper failed: {error}",
                            &[("error", msg.as_str())],
                        ),
                    });
                    self.push_state_to_ui(err_toast);
                }
            } else if let Some((attempt, due)) = self.pending_auto_resume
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

            // Event-driven Win32 wait: 0 ms latency for input/resize/minimize and duplicate-launch
            // single-instance activation, with near-0% idle CPU. Poll faster briefly during overlap
            // wallpaper hotswaps so the retiring worker exits within ~25 ms of frame 1.
            let timeout_ms = if self.supervisor.has_retiring() {
                25
            } else if self.active_external_downloads > 0 || self.yt_task_active {
                50
            } else if self.session.is_none() && self.pending_auto_resume.is_none() {
                1000
            } else {
                250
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

        // Strict teardown order: cancel external subprocesses -> destroy WebView2 UI ->
        // unregister hotkeys -> remove tray -> stop workers -> release single-instance mutex.
        self.yt_probe_cancel.store(true, Ordering::Release);
        self.yt_dl_cancel.store(true, Ordering::Release);
        self.session = None;
        self.hotkeys = None;
        self.tray = None;
        self.supervisor.stop();
        self.single_instance = None;

        // If shutting down for an auto-update, spawn the detached MSI upgrade helper AFTER all
        // workers, UI handles, and mutexes are released so `msiexec` overwrites cleanly and
        // automatically relaunches the upgraded `frame-rust.exe`.
        if let Some(msi_path) = self.pending_update_msi.take() {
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

    fn try_auto_resume(&mut self) -> bool {
        let assignments: Vec<(String, PathBuf)> = self
            .settings
            .monitors
            .iter()
            .filter(|(_, a)| a.wallpaper_path.exists())
            .map(|(k, a)| (k.clone(), a.wallpaper_path.clone()))
            .collect();
        if assignments.is_empty() {
            return false;
        }
        let mut all_ok = true;
        if let Some((_, default_path)) = assignments.iter().find(|(k, _)| k == "default") {
            let target_mon = self.settings.resolved_default_monitor().to_string();
            let title = self.find_title_for_path(default_path);
            if let Err(err) = self.supervisor.apply_on_monitor(
                &target_mon,
                default_path.clone(),
                title,
                &self.settings,
            ) {
                tracing::warn!("auto-resume skipped: {err}");
                all_ok = false;
            }
        } else {
            for (mon_key, wp_path) in assignments {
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
    }

    fn push_state_to_ui(&self, toast: Option<UiToast>) {
        let Some(ref session) = self.session else {
            return;
        };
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
            catalog: list_free_catalog(&installed_ids),
            update_info: self.latest_update.clone(),
            toast,
        };
        session.push_state(&snapshot);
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
            TrayCommand::TogglePause => {
                let next = !self.supervisor.is_paused();
                let res = self.supervisor.set_paused(next, &self.settings);
                self.sync_tray_tooltip();
                let toast = match res {
                    Ok(()) => Some(UiToast {
                        kind: "info".into(),
                        message: if next {
                            self.tr_ui("toast.wallpaperPaused", "Wallpaper paused (0% GPU)")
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
                let _ = self.settings.save(&self.config_path);
                let _ = self.supervisor.reload(&self.settings);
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
                self.running = false;
            }
        }
    }

    fn handle_ipc(&mut self, req: UiRequest) {
        match req {
            UiRequest::Bootstrap => {
                self.push_state_to_ui(None);
            }
            UiRequest::SetLanguage { language } => {
                self.settings.language = match language.as_str() {
                    "zh-CN" => "zh-CN",
                    "tr" => "tr",
                    _ => "en",
                }
                .to_string();
                if let Ok(mut guard) = self.language.write() {
                    *guard = self.settings.language.clone();
                }
                self.sync_tray_language();
                let _ = self.settings.save(&self.config_path);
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
                if save_default.unwrap_or(true) {
                    if target_mon == "default" {
                        self.settings.monitors.clear();
                    } else {
                        self.settings.monitors.remove("default");
                    }
                    self.settings
                        .set_monitor_wallpaper(target_mon.clone(), wp_path.clone());
                    let _ = self.settings.save(&self.config_path);
                }
                let res = self.supervisor.apply_on_monitor(
                    &target_mon,
                    wp_path,
                    title.clone(),
                    &self.settings,
                );
                self.sync_tray_tooltip();
                let toast = match res {
                    Ok(()) => Some(UiToast {
                        kind: "ok".into(),
                        message: match title.as_deref() {
                            Some(title) => self.tr_ui_fmt(
                                "toast.applied",
                                "Applied {title}",
                                &[("title", title)],
                            ),
                            None => self.tr_ui("toast.appliedWallpaper", "Applied wallpaper"),
                        },
                    }),
                    Err(e) => Some(UiToast {
                        kind: "error".into(),
                        message: e,
                    }),
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::StopWallpaper => {
                self.supervisor.stop();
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
                let _ = self.settings.save(&self.config_path);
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
                    && let Err(e) = self.supervisor.reload(&self.settings)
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
            UiRequest::SaveWallpaperDisplay {
                path,
                alignment,
                playback_speed,
                saturation,
                hue,
                brightness,
                contrast,
                gamma,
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
                self.settings
                    .set_full_display_override_for_path(&wp_path, disp);
                let save_res = self.settings.save(&self.config_path);
                self.sync_library_overrides();

                let mut reload_err = None;
                let was_active = self
                    .supervisor
                    .has_active_path(&normalize_wallpaper_key(&wp_path));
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
                        message: self
                            .tr_ui("toast.displaySaved", "Display alignment & speed saved"),
                    }),
                };
                self.push_state_to_ui(toast);
            }
            UiRequest::SetDisplayMode { mode } => {
                self.settings.display_mode = mode;
                self.settings.sanitize();
                let mut reload_err = None;
                if self.settings.display_mode == "span" || self.settings.display_mode == "clone" {
                    if let Some(active) = self.supervisor.active_path().map(PathBuf::from) {
                        let title = self.find_title_for_path(&active);
                        self.settings.monitors.clear();
                        self.settings
                            .set_monitor_wallpaper("default", active.clone());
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
                let prev_default = self.settings.resolved_default_monitor().to_string();
                self.settings.default_monitor = monitor_key;
                self.settings.sanitize();
                let new_default = self.settings.resolved_default_monitor().to_string();
                let mut reload_err = None;
                if prev_default != new_default
                    && self.settings.display_mode == "per_monitor"
                    && let Some(active) = self
                        .settings
                        .monitors
                        .get(&prev_default)
                        .map(|a| a.wallpaper_path.clone())
                        .filter(|p| p.exists())
                {
                    let title = self.find_title_for_path(&active);
                    if new_default == "default" {
                        self.settings.monitors.clear();
                    } else {
                        self.settings.monitors.remove(&prev_default);
                        self.settings.monitors.remove("default");
                    }
                    self.settings
                        .set_monitor_wallpaper(new_default.clone(), active.clone());
                    if prev_default != "default" && new_default != "default" {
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
                let reload_res = self.supervisor.reload(&self.settings);
                let toast = match (save_res, reload_res) {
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
            } => {
                self.settings.playlists = playlists;
                self.settings.active_playlist_id = active_playlist_id;
                self.settings.sanitize();
                let save_res = self.settings.save(&self.config_path);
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
            UiRequest::NextWallpaper => {
                self.advance_playlist();
            }
            UiRequest::DeleteDownloadedWallpaper { path } => {
                let wp_path = PathBuf::from(&path);
                if !is_managed_deletable_path(&wp_path) {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: self.tr_ui(
                            "toast.deleteNotAllowed",
                            "Only downloaded or Free Catalog wallpapers can be deleted from disk",
                        ),
                    }));
                } else {
                    let norm = normalize_wallpaper_key(&wp_path);
                    if self.supervisor.has_active_path(&norm) {
                        self.supervisor.stop();
                        self.sync_tray_tooltip();
                    }
                    let del_res = if wp_path.is_dir() {
                        std::fs::remove_dir_all(&wp_path)
                    } else {
                        std::fs::remove_file(&wp_path)
                    };
                    match del_res {
                        Ok(()) => {
                            self.settings.remove_imported_wallpaper(&wp_path);
                            self.settings.favorites.retain(|k| k != &norm);
                            for pl in &mut self.settings.playlists {
                                pl.items.retain(|k| k != &norm);
                            }
                            self.settings
                                .monitors
                                .retain(|_, m| normalize_wallpaper_key(&m.wallpaper_path) != norm);
                            let _ = self.settings.save(&self.config_path);
                            self.rescan_library();
                            self.push_state_to_ui(Some(UiToast {
                                kind: "ok".into(),
                                message: self
                                    .tr_ui("toast.deletedFromDisk", "Deleted wallpaper from disk"),
                            }));
                        }
                        Err(e) => {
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
            UiRequest::ImportDroppedPaths { paths } => {
                let mut added = 0usize;
                let mut added_folders = 0usize;
                let mut last_name = String::new();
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
                                added += 1;
                                continue;
                            }
                            Err(err) => {
                                self.push_state_to_ui(Some(UiToast {
                                    kind: "err".into(),
                                    message: err,
                                }));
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
                        if fname == "project.json" || fname == "scene.json" || ext == "pkg" {
                            chosen
                                .parent()
                                .map(std::path::Path::to_path_buf)
                                .unwrap_or(chosen)
                        } else if fname.ends_with(".model3.json")
                            || matches!(
                                ext.as_str(),
                                "mp4"
                                    | "mkv"
                                    | "webm"
                                    | "mov"
                                    | "avi"
                                    | "gif"
                                    | "png"
                                    | "jpg"
                                    | "jpeg"
                                    | "webp"
                                    | "bmp"
                                    | "html"
                                    | "htm"
                                    | "exe"
                            )
                        {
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
                if added > 0 || added_folders > 0 {
                    let _ = self.settings.save(&self.config_path);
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
                    self.push_state_to_ui(Some(UiToast {
                        kind: "ok".into(),
                        message: msg,
                    }));
                } else {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "info".into(),
                        message: self.tr_ui(
                            "toast.dropNoNew",
                            "No new supported wallpaper files found in drop",
                        ),
                    }));
                }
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
                pause_free_memory,
                mute_on_other_audio,
                display_mode,
                default_monitor,
                global_hotkeys_enabled,
                high_perf_gpu,
                close_to_tray,
                start_with_windows,
                sync_windows_wallpaper,
                sync_windows_lockscreen,
                check_for_updates,
                playlist_interval_minutes,
                playlist_favorites_only,
                playlist_shuffle,
                language,
                we_assets_override,
                extra_library_dirs,
            } => {
                let old_extra = self.settings.extra_library_dirs.clone();
                let old_assets = self.settings.we_assets_override.clone();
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
                if let Some(pfm) = pause_free_memory {
                    self.settings.pause_free_memory = pfm;
                }
                if let Some(mo) = mute_on_other_audio {
                    self.settings.mute_on_other_audio = mo;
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
                        && self.settings.display_mode == "per_monitor"
                        && let Some(active) = self
                            .settings
                            .monitors
                            .get(&prev_default)
                            .map(|a| a.wallpaper_path.clone())
                            .filter(|p| p.exists())
                    {
                        if new_default == "default" {
                            self.settings.monitors.clear();
                        } else {
                            self.settings.monitors.remove(&prev_default);
                            self.settings.monitors.remove("default");
                        }
                        self.settings
                            .set_monitor_wallpaper(new_default.clone(), active.clone());
                        rescoped_monitor = Some((prev_default, new_default, active));
                    }
                }
                if let Some(hk) = global_hotkeys_enabled {
                    self.settings.global_hotkeys_enabled = hk;
                }
                self.settings.high_perf_gpu = high_perf_gpu;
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
                    self.settings.playlist_interval_minutes = mins.min(1440);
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

                let save_res = self.settings.save(&self.config_path);
                if old_extra != self.settings.extra_library_dirs
                    || old_assets != self.settings.we_assets_override
                {
                    self.rescan_library();
                }
                let reload_res = if let Some((prev_mon, new_mon, active)) = rescoped_monitor {
                    let title = self.find_title_for_path(&active);
                    if prev_mon != "default" && new_mon != "default" {
                        self.supervisor.stop_monitor(&prev_mon);
                    }
                    self.supervisor
                        .apply_on_monitor(&new_mon, active, title, &self.settings)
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
                        let _ = self.settings.save(&self.config_path);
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
            UiRequest::SetScreensaver {
                enabled,
                timeout_minutes,
                wallpaper_path,
                muted,
            } => {
                let was_enabled = self.settings.screensaver.enabled;
                self.settings.screensaver = frame_scene::ScreensaverConfig {
                    enabled,
                    timeout_minutes,
                    wallpaper_path: wallpaper_path
                        .filter(|p| !p.trim().is_empty())
                        .map(PathBuf::from),
                    muted,
                };
                self.settings.sanitize();
                let minutes = self.settings.screensaver.timeout_minutes;
                let applied = if enabled || was_enabled {
                    crate::screensaver::set_enabled(enabled, minutes)
                } else {
                    Ok(())
                };
                if applied.is_err() {
                    self.settings.screensaver.enabled = was_enabled;
                }
                let toast = match applied.and(self.settings.save(&self.config_path)) {
                    Ok(()) => UiToast {
                        kind: "ok".into(),
                        message: if enabled {
                            self.tr_ui("toast.screensaverEnabled", "Screen saver is on")
                        } else {
                            self.tr_ui("toast.screensaverDisabled", "Screen saver is off")
                        },
                    },
                    Err(err) => UiToast {
                        kind: "error".into(),
                        message: err,
                    },
                };
                self.push_state_to_ui(Some(toast));
            }
            UiRequest::PreviewScreensaver { path } => {
                if let Err(err) = crate::screensaver::preview_now(std::path::Path::new(&path)) {
                    self.push_state_to_ui(Some(UiToast {
                        kind: "error".into(),
                        message: err,
                    }));
                }
            }
            UiRequest::DismissWorkshopNotice => {
                self.settings.workshop_notice_dismissed = true;
                let _ = self.settings.save(&self.config_path);
                self.push_state_to_ui(None);
            }
            UiRequest::FetchExternalSource { query } => {
                let tx = self.external_tx.clone();
                let installed_ids: BTreeSet<String> =
                    self.library.iter().map(|w| w.id.clone()).collect();
                std::thread::spawn(move || {
                    let result = fetch_external_source_page(&query, &installed_ids);
                    let _ = tx.send(result);
                });
            }
            UiRequest::DownloadExternalWallpaper { item, apply } => {
                let tx = self.external_dl_tx.clone();
                let ptx = self.external_dl_prog_tx.clone();
                let id = item.id.clone();
                let title = item.title.clone();
                self.active_external_downloads = self.active_external_downloads.saturating_add(1);
                std::thread::spawn(move || {
                    let result = download_external_wallpaper_with_progress(&item, |prog| {
                        let _ = ptx.send(prog);
                    });
                    let _ = tx.send(ExternalDownloadOutcome {
                        id,
                        title,
                        apply,
                        result,
                    });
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
                        if target_mon == "default" {
                            self.settings.monitors.clear();
                        } else {
                            self.settings.monitors.remove("default");
                        }
                        self.settings
                            .set_monitor_wallpaper(target_mon.clone(), dir.clone());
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
            UiRequest::ToggleFavorite { path } => {
                let wp_path = PathBuf::from(&path);
                let now_fav = self.settings.toggle_favorite(&wp_path);
                let _ = self.settings.save(&self.config_path);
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
                if let Some(chosen) = pick_folder_dialog(owner, title) {
                    if target == "weAssets" {
                        self.settings.we_assets_override = Some(chosen.clone());
                    } else if !self.settings.extra_library_dirs.contains(&chosen) {
                        self.settings.extra_library_dirs.push(chosen.clone());
                    }
                    let _ = self.settings.save(&self.config_path);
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
                    if crate::archive::is_supported_archive(&chosen) {
                        match crate::archive::extract_wallpaper_archive(&chosen) {
                            Ok(extracted) => {
                                self.rescan_library();
                                let message = self.tr_ui_fmt(
                                    "toast.extractedArchive",
                                    "Extracted {title} ({kind}) into library",
                                    &[
                                        ("title", extracted.title.as_str()),
                                        ("kind", extracted.kind_label),
                                    ],
                                );
                                self.push_state_to_ui(Some(UiToast {
                                    kind: "ok".into(),
                                    message,
                                }));
                            }
                            Err(err) => {
                                self.push_state_to_ui(Some(UiToast {
                                    kind: "err".into(),
                                    message: err,
                                }));
                            }
                        }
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
                    let _ = self.settings.save(&self.config_path);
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
                if let Some(chosen) = pick_folder_dialog(owner, title) {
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
                    let _ = self.settings.save(&self.config_path);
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
                if self.settings.remove_imported_wallpaper(&wp_path) {
                    let _ = self.settings.save(&self.config_path);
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
                        self.settings.set_monitor_wallpaper("default", dir.clone());
                        let _ = self.settings.save(&self.config_path);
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
                if is_portable_install() {
                    if let Some(url) = release_url {
                        let _ = open_external_uri(&url);
                    }
                    return;
                }
                if let Some(url) = msi_url {
                    if self.update_download_in_flight {
                        return;
                    }
                    self.update_download_in_flight = true;
                    let tx = self.install_update_tx.clone();
                    let ptx = self.update_progress_tx.clone();
                    let expected_size = self.latest_update.as_ref().and_then(|u| u.msi_size_bytes);
                    let expected_sha256 = self
                        .latest_update
                        .as_ref()
                        .and_then(|u| u.msi_sha256.clone());
                    let sha256sums_url = self
                        .latest_update
                        .as_ref()
                        .and_then(|u| u.sha256sums_url.clone());
                    std::thread::spawn(move || {
                        let res = download_msi_with_progress(
                            &url,
                            msi_name.as_deref(),
                            expected_size,
                            expected_sha256.as_deref(),
                            sha256sums_url.as_deref(),
                            |prog| {
                                let _ = ptx.send(prog);
                            },
                        );
                        let _ = tx.send(res);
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
            UiRequest::OpenLogsFolder => {
                let dir = crate::logs_dir();
                let _ = std::fs::create_dir_all(&dir);
                let _ = Command::new("explorer.exe").arg(&dir).spawn();
            }
            UiRequest::OpenFolder { path } => {
                if let Some(dir) = resolve_existing_dir(&path) {
                    let _ = Command::new("explorer.exe").arg(dir).spawn();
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
    }

    fn sync_library_overrides(&mut self) {
        for item in &mut self.library {
            let p = std::path::Path::new(&item.path);
            item.overrides = self.settings.property_overrides_for_path(p);
            let audio_ov = self.settings.audio_override_for_path(p);
            item.audio_muted = audio_ov.muted;
            item.audio_volume = audio_ov.volume;
            let disp = self.settings.display_override_for_path(p);
            item.alignment = disp.alignment;
            item.playback_speed = disp.playback_speed;
            item.saturation = disp.saturation;
            item.hue = disp.hue;
            item.brightness = disp.brightness;
            item.contrast = disp.contrast;
            item.gamma = disp.gamma;
        }
    }

    /// Moves every rotating display on to its next wallpaper (see [`rotation_targets`]).
    fn advance_playlist(&mut self) {
        let pool: Vec<(String, PathBuf, String)> = {
            let playlist = self
                .settings
                .active_playlist_id
                .as_ref()
                .and_then(|id| self.settings.playlists.iter().find(|p| &p.id == id))
                .map(|p| p.items.iter().map(String::as_str).collect::<BTreeSet<_>>());
            self.library
                .iter()
                .filter(|w| match &playlist {
                    Some(keys) => keys.contains(w.norm_key.as_str()),
                    None => !self.settings.playlist_favorites_only || w.is_favorite,
                })
                .map(|w| (w.norm_key.clone(), PathBuf::from(&w.path), w.title.clone()))
                .collect()
        };
        if pool.is_empty() {
            return;
        }
        let keys: Vec<&str> = pool.iter().map(|(key, _, _)| key.as_str()).collect();
        let connected = enumerate_monitors()
            .ok()
            .map(|ms| ms.into_iter().map(|m| m.device_name).collect());

        let mut picks: Vec<(String, usize)> = Vec::new();
        for target in rotation_targets(&self.settings, connected.as_ref()) {
            let current = self
                .settings
                .monitors
                .get(&target)
                .map(|a| a.wallpaper_path.as_path())
                .or_else(|| self.supervisor.active_path())
                .map(normalize_wallpaper_key)
                .unwrap_or_default();
            let start = if self.settings.playlist_shuffle {
                self.shuffle_nonce = self.shuffle_nonce.wrapping_add(1);
                let ticks_100ns = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1u64, |d| (d.as_nanos() / 100) as u64);
                shuffle_start_index(ticks_100ns, self.shuffle_nonce)
            } else {
                self.playlist_cursor + 1
            };
            let used: Vec<usize> = picks.iter().map(|(_, idx)| *idx).collect();
            let Some(idx) = pick_next(&keys, start, &current, &used) else {
                continue;
            };
            if !self.settings.playlist_shuffle {
                self.playlist_cursor = idx;
            }
            picks.push((target, idx));
        }
        if picks.is_empty() {
            return;
        }

        for (target, idx) in &picks {
            if target == "default" {
                self.settings.monitors.clear();
            } else {
                self.settings.monitors.remove("default");
            }
            self.settings
                .set_monitor_wallpaper(target.clone(), pool[*idx].1.clone());
        }
        let _ = self.settings.save(&self.config_path);

        let mut switched: Vec<&str> = Vec::new();
        for (target, idx) in &picks {
            let (_, path, title) = &pool[*idx];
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
                    "toast.switchedTo",
                    "Switched to {title}",
                    &[("title", &switched.join(", "))],
                ),
            }));
        }
    }
}

/// Monitor keys a playlist rotation advances, each with its own wallpaper.
///
/// With independent per-display assignments this is every assigned display, so rotating never
/// links displays the user set up separately. `connected` limits it to attached displays (`None`
/// when they could not be enumerated); detached ones keep their saved assignment.
fn rotation_targets(settings: &AppSettings, connected: Option<&BTreeSet<String>>) -> Vec<String> {
    let default_mon = settings.resolved_default_monitor();
    if default_mon != "default" || !settings.display_mode.eq_ignore_ascii_case("per_monitor") {
        return vec![default_mon.to_string()];
    }
    let assigned: Vec<&String> = settings
        .monitors
        .keys()
        .filter(|k| *k != "default")
        .collect();
    if assigned.is_empty() {
        return vec!["default".to_string()];
    }
    assigned
        .into_iter()
        .filter(|k| connected.is_none_or(|c| c.contains(*k)))
        .cloned()
        .collect()
}

/// First pool index from `start` (wrapping) that is neither `current` nor already `used` by another
/// display in this rotation, relaxing those rules in turn when the pool is too small.
fn pick_next(keys: &[&str], start: usize, current: &str, used: &[usize]) -> Option<usize> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_ui_language_detection_uses_supported_languages_and_falls_back_to_english() {
        assert_eq!(language_from_windows_lang_id(0x0804), "zh-CN"); // Chinese (PRC)
        assert_eq!(language_from_windows_lang_id(0x0404), "zh-CN"); // Chinese (Taiwan)
        assert_eq!(language_from_windows_lang_id(0x041f), "tr"); // Turkish (Turkey)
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
}
