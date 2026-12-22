//! High-level multi-monitor desktop host orchestrator:
//! hidden observer window (`WM_DISPLAYCHANGE`, `WM_DPICHANGED`, `TaskbarCreated`,
//! `WM_INPUT`, `WM_POWERBROADCAST`, `WM_WTSSESSION_CHANGE`), per-monitor embedded
//! windows, zero-busy-spin waiting, and clean exit restoration.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::RegisterPowerSettingNotification;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
};
use windows::Win32::UI::HiDpi::{GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DispatchMessageW, GWLP_USERDATA,
    GetClientRect, GetWindowLongPtrW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassW, RegisterWindowMessageW,
    SetWindowLongPtrW, TranslateMessage, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_INPUT,
    WM_POWERBROADCAST, WM_QUIT, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_OVERLAPPED, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
use windows::core::{GUID, PCWSTR};

use crate::embed::{
    DesktopEmbedTarget, host_window_target, probe_and_prepare_desktop, refresh_desktop_surface,
};
use crate::error::{DesktopHostError, Result, last_win32_err, win32_err};
use crate::input::{CursorSnapshot, decode_raw_mouse_buttons, register_raw_mouse_input};
use crate::monitor::{
    MonitorInfo, MonitorTopologyDiff, PixelRect, enable_per_monitor_dpi_awareness,
    enumerate_monitors,
};
use crate::pause::{
    PauseReason, evaluate_app_rule_mute, evaluate_pause_states, sample_live_pause_signals,
};
use crate::raii::{
    OwnedHwnd, PowerNotifyGuard, WindowClassGuard, WtsSessionNotifyGuard, to_wide_null,
};
use crate::window::{Synthetic24h2Host, WallpaperWindow};
pub use crate::{DesktopHostConfig, HostFrameEvents};

/// `GUID_POWER_SAVING_STATUS` (`{E00958C0-C213-4ACE-AC77-FECCED2EEEA5}`).
const GUID_POWER_SAVING_STATUS: GUID = GUID::from_u128(0xE009_58C0_C213_4ACE_AC77_FECC_ED2E_EEA5);

static OBSERVER_CLASS_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// Shared atomic flags toggled from the hidden observer `wnd_proc` without locking.
struct ObserverFlags {
    taskbar_created_msg: AtomicU32,
    display_changed: AtomicBool,
    explorer_restarted: AtomicBool,
    cursor_dirty: AtomicBool,
    raw_lbutton_downs: AtomicU32,
    raw_lbutton_ups: AtomicU32,
    power_changed: AtomicBool,
    session_locked: AtomicBool,
    quit_requested: AtomicBool,
}

impl ObserverFlags {
    fn new(taskbar_created_msg: u32) -> Self {
        Self {
            taskbar_created_msg: AtomicU32::new(taskbar_created_msg),
            display_changed: AtomicBool::new(false),
            explorer_restarted: AtomicBool::new(false),
            cursor_dirty: AtomicBool::new(false),
            raw_lbutton_downs: AtomicU32::new(0),
            raw_lbutton_ups: AtomicU32::new(0),
            power_changed: AtomicBool::new(false),
            session_locked: AtomicBool::new(false),
            quit_requested: AtomicBool::new(false),
        }
    }
}

/// Multi-monitor Windows desktop host owning per-monitor embedded wallpaper windows
/// and a hidden top-level observer window for display, shell, power, and input events.
pub struct DesktopHost {
    config: DesktopHostConfig,
    target: DesktopEmbedTarget,
    windows: Vec<WallpaperWindow>,
    monitors_cache: Vec<MonitorInfo>,
    observer_hwnd: OwnedHwnd,
    _observer_class: WindowClassGuard,
    _wts_guard: Option<WtsSessionNotifyGuard>,
    _power_guard: Option<PowerNotifyGuard>,
    _synthetic_host: Option<Synthetic24h2Host>,
    flags: Box<ObserverFlags>,
    last_cursor: Option<CursorSnapshot>,
    last_pause_states: Arc<HashMap<String, PauseReason>>,
    last_app_rule_mute: bool,
}

impl DesktopHost {
    /// Initializes Per-Monitor V2 DPI awareness, locates the desktop embedding target,
    /// spawns one embedded window per monitor, and registers shell/power/input observers.
    pub fn new(config: DesktopHostConfig) -> Result<Self> {
        let _ = enable_per_monitor_dpi_awareness();
        if let Some(host) = config.host_window {
            // Windows rejects `SetParent` between different DPI modes, and the screen saver dialog
            // picks its own, so create our windows in whichever mode the host window uses.
            // SAFETY: An invalid handle yields a null context, which leaves the thread unchanged.
            unsafe {
                SetThreadDpiAwarenessContext(GetWindowDpiAwarenessContext(HWND(
                    host.hwnd as *mut _,
                )));
            }
        }

        let (synthetic_host, target, monitors) = if config.synthetic_host {
            let bounds = PixelRect::new(0, 0, 1280, 720);
            let synth = Synthetic24h2Host::create(bounds)?;
            let target = synth.as_embed_target();
            let mon = MonitorInfo {
                device_name: "SYNTHETIC_DISPLAY1".to_string(),
                handle: 1,
                bounds,
                work_area: bounds,
                dpi_x: 96,
                dpi_y: 96,
                is_primary: true,
            };
            (Some(synth), target, vec![mon])
        } else {
            let target = match config.host_window {
                Some(host) => host_window_target(HWND(host.hwnd as *mut _))?,
                None => probe_and_prepare_desktop()?,
            };
            let mut monitors = enumerate_monitors()?;
            if config.host_window.is_some_and(|h| h.fit) {
                monitors = vec![monitor_filling_window(target.parent_hwnd, &monitors)?];
            } else if let Some(ref only_dev) = config.target_monitor {
                monitors.retain(|m| m.device_name.eq_ignore_ascii_case(only_dev));
                if monitors.is_empty() {
                    return Err(DesktopHostError::NoMonitorsFound);
                }
            } else if config.span_all_monitors && monitors.len() > 1 {
                let mut left = i32::MAX;
                let mut top = i32::MAX;
                let mut right = i32::MIN;
                let mut bottom = i32::MIN;
                let mut primary = monitors[0].clone();
                for m in &monitors {
                    left = left.min(m.bounds.left);
                    top = top.min(m.bounds.top);
                    right = right.max(m.bounds.right);
                    bottom = bottom.max(m.bounds.bottom);
                    if m.is_primary {
                        primary = m.clone();
                    }
                }
                let union = PixelRect::new(left, top, right, bottom);
                monitors = vec![MonitorInfo {
                    device_name: "SPAN_ALL".to_string(),
                    handle: primary.handle,
                    bounds: union,
                    work_area: union,
                    dpi_x: primary.dpi_x,
                    dpi_y: primary.dpi_y,
                    is_primary: true,
                }];
            }
            (None, target, monitors)
        };

        let taskbar_msg_wide = to_wide_null("TaskbarCreated");
        // SAFETY: `taskbar_msg_wide` is NUL-terminated UTF-16.
        let taskbar_created_msg =
            unsafe { RegisterWindowMessageW(PCWSTR::from_raw(taskbar_msg_wide.as_ptr())) };

        let flags = Box::new(ObserverFlags::new(taskbar_created_msg));
        let (observer_hwnd, observer_class) = create_observer_window(&flags)?;

        if config.enable_raw_mouse_input
            && let Err(err) = register_raw_mouse_input(observer_hwnd.raw())
        {
            tracing::warn!(error = %err, "failed to register raw mouse input; continuing without cursor forwarding");
        }

        // SAFETY: Registering `observer_hwnd` for lock/unlock notifications; cleaned up via RAII guard.
        let wts_guard = unsafe {
            WTSRegisterSessionNotification(observer_hwnd.raw(), NOTIFY_FOR_THIS_SESSION)
                .ok()
                .map(|()| WtsSessionNotifyGuard::from_raw(observer_hwnd.raw()))
        };

        // SAFETY: Registering `observer_hwnd` for `GUID_POWER_SAVING_STATUS` notifications; cleaned up via RAII guard.
        let power_guard = unsafe {
            RegisterPowerSettingNotification(
                windows::Win32::Foundation::HANDLE(observer_hwnd.raw().0),
                &GUID_POWER_SAVING_STATUS,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
            .ok()
            .map(|h| PowerNotifyGuard::from_raw(h))
        };

        let mut windows = Vec::with_capacity(monitors.len());
        for mon in monitors {
            let win = WallpaperWindow::create_embedded_with_visibility(
                mon,
                &target,
                config.composition_hint,
                !config.start_hidden,
            )?;
            windows.push(win);
        }

        let monitors_cache: Vec<MonitorInfo> =
            windows.iter().map(|w| w.monitor().clone()).collect();
        let mut host = Self {
            config,
            target,
            windows,
            monitors_cache,
            observer_hwnd,
            _observer_class: observer_class,
            _wts_guard: wts_guard,
            _power_guard: power_guard,
            _synthetic_host: synthetic_host,
            flags,
            last_cursor: None,
            last_pause_states: Arc::new(HashMap::new()),
            last_app_rule_mute: false,
        };
        host.refresh_pause_states();
        Ok(host)
    }

    /// Returns the slice of active per-monitor embedded windows.
    #[must_use]
    pub fn windows(&self) -> &[WallpaperWindow] {
        &self.windows
    }

    /// Reveals all embedded wallpaper windows created with `start_hidden: true`.
    pub fn reveal_windows(&self) {
        for win in &self.windows {
            win.show(&self.target);
        }
    }

    /// Returns the active desktop embedding target metadata.
    #[must_use]
    pub const fn embed_target(&self) -> &DesktopEmbedTarget {
        &self.target
    }

    /// Returns the last sampled per-monitor pause states.
    #[must_use]
    pub fn pause_states(&self) -> &HashMap<String, PauseReason> {
        &self.last_pause_states
    }

    /// Returns the last sampled cursor position, if any.
    #[must_use]
    pub const fn last_cursor(&self) -> Option<&CursorSnapshot> {
        self.last_cursor.as_ref()
    }

    /// Re-pins all embedded wallpaper windows strictly behind `SHELLDLL_DefView` if a child
    /// surface (such as WebView2 or `libmpv`) floated above desktop icons.
    pub fn ensure_behind_icons(&self) {
        if !self.config.synthetic_host {
            for win in &self.windows {
                crate::embed::ensure_window_behind_icons(win.hwnd(), &self.target);
            }
        }
    }

    /// Samples the live cursor position directly via `GetCursorPos` once per frame
    /// without waking the host thread on high-frequency `WM_INPUT` mouse interrupts.
    pub fn sample_cursor_now(&mut self) -> Option<&CursorSnapshot> {
        crate::input::sample_cursor_snapshot_into(&mut self.last_cursor, &self.monitors_cache);
        self.last_cursor.as_ref()
    }

    /// Enables asynchronous background Raw Input (`RIDEV_INPUTSINK`) on the observer window
    /// after initialization (used on-demand only for interactive wallpapers with cursor handlers).
    pub fn enable_raw_mouse_input_now(&self) -> Result<()> {
        register_raw_mouse_input(self.observer_hwnd.raw())
    }

    /// Drains hardware-latched primary mouse button `(downs, ups)` captured via `WM_INPUT`
    /// since the previous call so fast desktop clicks are never dropped or stolen by other apps.
    #[must_use]
    pub fn take_raw_left_button_events(&self) -> (u32, u32) {
        let downs = self.flags.raw_lbutton_downs.swap(0, Ordering::AcqRel);
        let ups = self.flags.raw_lbutton_ups.swap(0, Ordering::AcqRel);
        (downs, ups)
    }

    /// Sleeps efficiently in the OS kernel until either a Win32 message arrives
    /// or `timeout_ms` elapses (zero busy-spinning when paused or pacing frames).
    pub fn wait_for_events(&self, timeout_ms: u32) {
        // SAFETY: Waiting on zero kernel handles with `QS_ALLINPUT` yields the CPU cleanly
        // until any message arrives in this thread's queue or `timeout_ms` expires.
        unsafe {
            let _ = MsgWaitForMultipleObjectsEx(None, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }

    /// Drains pending Win32 messages, reconciles monitor hotplug / Explorer restarts,
    /// updates cursor coordinates, and refreshes pause states.
    pub fn poll_events(&mut self, check_pause_now: bool) -> Result<HostFrameEvents> {
        self.drain_win32_messages();

        let mut out = HostFrameEvents {
            quit_requested: self.flags.quit_requested.load(Ordering::Acquire),
            ..HostFrameEvents::default()
        };

        if !self.config.synthetic_host
            && self.config.host_window.is_none()
            && self.flags.explorer_restarted.swap(false, Ordering::AcqRel)
        {
            tracing::info!("Explorer restart detected (TaskbarCreated); re-embedding monitors");
            if let Ok(new_target) = probe_and_prepare_desktop() {
                self.target = new_target;
                for win in &mut self.windows {
                    let mon = win.monitor().clone();
                    if let Err(err) = win.reattach(mon, &self.target) {
                        tracing::warn!(error = %err, "failed to reattach window after Explorer restart");
                    }
                }
                out.explorer_reattached = true;
                self.sync_monitors_cache();
            }
        }

        if !self.config.synthetic_host
            && self.config.host_window.is_none_or(|h| !h.fit)
            && self.flags.display_changed.swap(false, Ordering::AcqRel)
        {
            out.topology_diff = self.reconcile_monitors()?;
        }

        if self.flags.cursor_dirty.swap(false, Ordering::AcqRel) {
            crate::input::sample_cursor_snapshot_into(&mut self.last_cursor, &self.monitors_cache);
            out.cursor = self.last_cursor.clone();
        }

        let power_dirty = self.flags.power_changed.swap(false, Ordering::AcqRel);
        if check_pause_now || power_dirty {
            self.refresh_pause_states();
            if !self.config.synthetic_host {
                for win in &self.windows {
                    crate::embed::ensure_window_behind_icons(win.hwnd(), &self.target);
                }
            }
        }
        out.pause_states = Arc::clone(&self.last_pause_states);
        out.app_rule_mute = self.last_app_rule_mute;

        Ok(out)
    }

    fn drain_win32_messages(&self) {
        let mut msg = MSG::default();
        // SAFETY: Standard Win32 non-blocking message pump on the owning thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    self.flags.quit_requested.store(true, Ordering::Release);
                    break;
                }
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
    }

    fn reconcile_monitors(&mut self) -> Result<MonitorTopologyDiff> {
        let previous: Vec<MonitorInfo> = self.windows.iter().map(|w| w.monitor().clone()).collect();
        let mut current = enumerate_monitors()?;
        if let Some(ref only_dev) = self.config.target_monitor {
            current.retain(|m| m.device_name.eq_ignore_ascii_case(only_dev));
        }
        let diff = MonitorTopologyDiff::compute(&previous, &current);

        if diff.is_empty() {
            return Ok(diff);
        }

        tracing::info!(
            added = diff.added.len(),
            updated = diff.updated.len(),
            removed = diff.removed.len(),
            "reconciling monitor topology change"
        );

        let removed_set: HashSet<&str> = diff.removed.iter().map(String::as_str).collect();
        self.windows
            .retain(|w| !removed_set.contains(w.monitor().device_name.as_str()));

        for updated_mon in &diff.updated {
            if let Some(win) = self
                .windows
                .iter_mut()
                .find(|w| w.monitor().device_name == updated_mon.device_name)
            {
                win.reattach(updated_mon.clone(), &self.target)?;
            }
        }

        for added_mon in &diff.added {
            let win = WallpaperWindow::create_embedded(
                added_mon.clone(),
                &self.target,
                self.config.composition_hint,
            )?;
            self.windows.push(win);
        }

        self.sync_monitors_cache();
        Ok(diff)
    }

    fn sync_monitors_cache(&mut self) {
        self.monitors_cache.clear();
        self.monitors_cache
            .extend(self.windows.iter().map(|w| w.monitor().clone()));
    }

    fn refresh_pause_states(&mut self) {
        let mut ignored = HashSet::with_capacity(self.windows.len() + 2);
        ignored.insert(self.observer_hwnd.as_isize());
        for w in &self.windows {
            ignored.insert(w.hwnd_isize());
        }
        if let Some(synth) = &self._synthetic_host {
            ignored.insert(synth.parent_hwnd_isize());
            ignored.insert(synth.overlay_hwnd_isize());
        }

        let locked = self.flags.session_locked.load(Ordering::Acquire);
        let query_fg_exe = !self.config.pause_policy.app_rules.is_empty();
        let signals = sample_live_pause_signals(locked, &ignored, query_fg_exe);
        let evaluated =
            evaluate_pause_states(&self.monitors_cache, &signals, &self.config.pause_policy);
        self.last_app_rule_mute = evaluate_app_rule_mute(&signals, &self.config.pause_policy);

        let unchanged = evaluated.len() == self.last_pause_states.len()
            && evaluated
                .iter()
                .all(|(name, reason)| self.last_pause_states.get(name) == Some(reason));
        if !unchanged {
            let map = Arc::make_mut(&mut self.last_pause_states);
            map.clear();
            for (name, reason) in evaluated {
                map.insert(name, reason);
            }
        }
    }
}

impl Drop for DesktopHost {
    fn drop(&mut self) {
        // Clear GWLP_USERDATA before destroying the observer window so `observer_wnd_proc`
        // cannot dereference `self.flags` during `WM_DESTROY`/`WM_NCDESTROY`.
        // SAFETY: Clearing user data on our own valid observer window before teardown.
        unsafe {
            let _ = SetWindowLongPtrW(self.observer_hwnd.raw(), GWLP_USERDATA, 0);
        }
        // Explicitly destroy child wallpaper windows before refreshing the desktop surface.
        self.windows.clear();
        refresh_desktop_surface(self.target.parent_hwnd);
    }
}

/// Describes `hwnd`'s client area as a single monitor so one wallpaper fills it.
fn monitor_filling_window(hwnd: HWND, monitors: &[MonitorInfo]) -> Result<MonitorInfo> {
    let base = monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .ok_or(DesktopHostError::NoMonitorsFound)?;
    let mut client = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: `hwnd` was validated by `host_window_target`; both out-pointers are writable.
    unsafe {
        GetClientRect(hwnd, &mut client).map_err(|e| win32_err("GetClientRect", e))?;
        let _ = ClientToScreen(hwnd, &mut origin);
    }
    if client.right <= 0 || client.bottom <= 0 {
        return Err(DesktopHostError::InvalidWindowHandle(
            "host window is empty",
        ));
    }
    let bounds = PixelRect::new(
        origin.x,
        origin.y,
        origin.x + client.right,
        origin.y + client.bottom,
    );
    Ok(MonitorInfo {
        device_name: "HOST_WINDOW".to_string(),
        bounds,
        work_area: bounds,
        is_primary: true,
        ..base.clone()
    })
}

fn create_observer_window(flags: &ObserverFlags) -> Result<(OwnedHwnd, WindowClassGuard)> {
    // SAFETY: Passing `None` retrieves the current module handle.
    let hmodule =
        unsafe { GetModuleHandleW(None) }.map_err(|e| win32_err("GetModuleHandleW", e))?;
    let hinstance = HINSTANCE(hmodule.0);

    let id = OBSERVER_CLASS_COUNTER.fetch_add(1, Ordering::Relaxed);
    let class_name_wide = to_wide_null(&format!("FrameRustObserverWindow_{id}"));
    let wc = WNDCLASSW {
        lpfnWndProc: Some(observer_wnd_proc),
        hInstance: hinstance,
        lpszClassName: PCWSTR::from_raw(class_name_wide.as_ptr()),
        ..Default::default()
    };

    // SAFETY: `wc` uses a valid NUL-terminated UTF-16 class name and `observer_wnd_proc`.
    if unsafe { RegisterClassW(&wc) } == 0 {
        return Err(last_win32_err("RegisterClassW(observer)"));
    }
    // SAFETY: `class_name_wide` was just registered against `hinstance`.
    let class_guard = unsafe { WindowClassGuard::new(class_name_wide, hinstance) };

    let title_wide = to_wide_null("frame-rust-observer");
    // Hidden top-level window (NOT `HWND_MESSAGE`) so it receives broadcast messages
    // like `WM_DISPLAYCHANGE`, `TaskbarCreated`, and `WM_POWERBROADCAST`.
    // SAFETY: Valid class name, title, and module handle.
    let raw_hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            class_guard.as_pcwstr(),
            PCWSTR::from_raw(title_wide.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| win32_err("CreateWindowExW(observer)", e))?;

    if raw_hwnd.0.is_null() {
        return Err(DesktopHostError::InvalidWindowHandle(
            "CreateWindowExW(observer) returned null",
        ));
    }

    let flags_ptr = std::ptr::from_ref(flags) as isize;
    // SAFETY: `flags` is heap-allocated in `Box<ObserverFlags>` owned by `DesktopHost`,
    // and `Drop` clears `GWLP_USERDATA` to 0 before `flags` is dropped.
    unsafe {
        let _ = SetWindowLongPtrW(raw_hwnd, GWLP_USERDATA, flags_ptr);
    }

    // SAFETY: `raw_hwnd` was freshly created on this thread and is exclusively owned here.
    Ok((unsafe { OwnedHwnd::from_raw(raw_hwnd) }, class_guard))
}

unsafe extern "system" fn observer_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Reading `GWLP_USERDATA` stored by `create_observer_window` (cleared to 0 in `Drop`).
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr != 0 {
        // SAFETY: Non-zero `ptr` points to a live `ObserverFlags` owned by `DesktopHost`.
        let flags = unsafe { &*(ptr as *const ObserverFlags) };
        let taskbar_msg = flags.taskbar_created_msg.load(Ordering::Relaxed);

        if taskbar_msg != 0 && msg == taskbar_msg {
            flags.explorer_restarted.store(true, Ordering::Release);
        } else {
            match msg {
                WM_DISPLAYCHANGE | WM_DPICHANGED => {
                    flags.display_changed.store(true, Ordering::Release);
                }
                WM_INPUT => {
                    flags.cursor_dirty.store(true, Ordering::Release);
                    let (left_down, left_up) = decode_raw_mouse_buttons(lparam);
                    if left_down {
                        flags.raw_lbutton_downs.fetch_add(1, Ordering::AcqRel);
                    }
                    if left_up {
                        flags.raw_lbutton_ups.fetch_add(1, Ordering::AcqRel);
                    }
                }
                WM_POWERBROADCAST => {
                    flags.power_changed.store(true, Ordering::Release);
                }
                WM_WTSSESSION_CHANGE => {
                    if wparam.0 == WTS_SESSION_LOCK as usize {
                        flags.session_locked.store(true, Ordering::Release);
                        flags.power_changed.store(true, Ordering::Release);
                    } else if wparam.0 == WTS_SESSION_UNLOCK as usize {
                        flags.session_locked.store(false, Ordering::Release);
                        flags.power_changed.store(true, Ordering::Release);
                    }
                }
                _ => {}
            }
        }
    }

    // SAFETY: Delegating unhandled messages to `DefWindowProcW`.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_desktop_host_initializes_polls_and_tears_down_cleanly() {
        let mut host = DesktopHost::new(DesktopHostConfig {
            synthetic_host: true,
            ..DesktopHostConfig::default()
        })
        .expect("synthetic DesktopHost should initialize");

        assert_eq!(host.windows().len(), 1);
        host.wait_for_events(1);
        let events = host.poll_events(true).expect("poll_events should succeed");
        assert!(!events.quit_requested);
        assert!(events.topology_diff.is_empty());
        assert_eq!(events.pause_states.len(), 1);
    }

    #[test]
    fn host_window_parents_wallpaper_and_fills_client_area() {
        let parent = Synthetic24h2Host::create(PixelRect::new(40, 30, 360, 210))
            .expect("parent window should be created");
        let host = DesktopHost::new(DesktopHostConfig {
            host_window: Some(crate::HostWindow {
                hwnd: parent.parent_hwnd_isize(),
                fit: true,
            }),
            pause_policy: crate::PausePolicy::disabled(),
            enable_raw_mouse_input: false,
            ..DesktopHostConfig::default()
        })
        .expect("host window should be accepted");

        assert_eq!(host.windows().len(), 1);
        let live = host.windows()[0].inspect_live_state();
        assert_eq!(live.parent, Some(parent.parent_hwnd_isize()));
        assert_eq!(live.screen_rect, Some(PixelRect::new(40, 30, 360, 210)));
    }

    #[test]
    fn host_window_rejects_dead_handles() {
        let res = DesktopHost::new(DesktopHostConfig {
            host_window: Some(crate::HostWindow {
                hwnd: 0,
                fit: false,
            }),
            ..DesktopHostConfig::default()
        });
        assert!(res.is_err());
    }
}
