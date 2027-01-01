//! High-level multi-monitor desktop host orchestrator:
//! hidden observer window (`WM_DISPLAYCHANGE`, `WM_DPICHANGED`, `TaskbarCreated`,
//! `WM_INPUT`, `WM_POWERBROADCAST`, `WM_WTSSESSION_CHANGE`), per-monitor embedded
//! windows, zero-busy-spin waiting, and clean exit restoration.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DispatchMessageW, GWLP_USERDATA,
    GetWindowLongPtrW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW, PostMessageW, PostThreadMessageW, QS_ALLINPUT,
    RegisterClassW, RegisterWindowMessageW, SetWindowLongPtrW, TranslateMessage, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_INPUT, WM_NULL, WM_POWERBROADCAST, WM_QUIT, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPED, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
use windows::core::{GUID, PCWSTR};

use crate::embed::{DesktopEmbedTarget, probe_and_prepare_desktop, refresh_desktop_surface};
use crate::error::{DesktopHostError, Result, last_win32_err, win32_err};
use crate::input::{
    CursorSnapshot, decode_raw_mouse, register_raw_mouse_input, unregister_raw_mouse_input,
};
use crate::monitor::{
    MonitorInfo, MonitorTopologyDiff, PixelRect, enable_per_monitor_dpi_awareness,
    enumerate_monitors,
};
use crate::pause::{
    PausePolicy, PauseReason, describe_covering_window, evaluate_app_rule_mute,
    evaluate_pause_states, evaluate_window_mute, new_policy, sample_focused_app,
    sample_live_pause_signals,
};
use crate::raii::{
    FrameTimer, OwnedHwnd, PowerNotifyGuard, WindowClassGuard, WtsSessionNotifyGuard, to_wide_null,
};
use crate::window::{Synthetic24h2Host, WallpaperWindow};
pub use crate::{DesktopHostConfig, HostFrameEvents};

/// `GUID_POWER_SAVING_STATUS` (`{E00958C0-C213-4ACE-AC77-FECCED2EEEA5}`).
const GUID_POWER_SAVING_STATUS: GUID = GUID::from_u128(0xE009_58C0_C213_4ACE_AC77_FECC_ED2E_EEA5);

/// `GUID_ENERGY_SAVER_STATUS`, Windows 11 24H2 and later. Older versions never send it.
const GUID_ENERGY_SAVER_STATUS: GUID = GUID::from_u128(0x550E_8400_E29B_41D4_A716_4466_5544_0000);

static OBSERVER_CLASS_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// The pause by the user, and the thread to wake for it and for new rules.
static MANUAL_PAUSE: AtomicBool = AtomicBool::new(false);
static HOST_THREAD: AtomicU32 = AtomicU32::new(0);

/// Shared atomic flags toggled from the hidden observer `wnd_proc` without locking.
struct ObserverFlags {
    taskbar_created_msg: AtomicU32,
    display_changed: AtomicBool,
    explorer_restarted: AtomicBool,
    cursor_dirty: AtomicBool,
    raw_lbutton_downs: AtomicU32,
    raw_lbutton_ups: AtomicU32,
    raw_wheel: AtomicI32,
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
            raw_wheel: AtomicI32::new(0),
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
    moved_behind_icons: u32,
    observer_hwnd: OwnedHwnd,
    wake_hwnd: Arc<Mutex<Option<isize>>>,
    _observer_class: WindowClassGuard,
    _wts_guard: Option<WtsSessionNotifyGuard>,
    _power_guard: Option<PowerNotifyGuard>,
    _energy_saver_guard: Option<PowerNotifyGuard>,
    _synthetic_host: Option<Synthetic24h2Host>,
    flags: Box<ObserverFlags>,
    last_cursor: Option<CursorSnapshot>,
    last_pause_states: Arc<HashMap<String, PauseReason>>,
    /// Whether `last_pause_states` is that of a pause by the user.
    manual_pause: bool,
    /// Whether [`Self::capture_wheel`] has raw mouse input on.
    capturing_wheel: bool,
    last_app_rule_mute: bool,
    last_window_mute: bool,
    /// Window of the application in use, while the policy pauses for any.
    focused_app: Option<isize>,
    frame_timer: Option<FrameTimer>,
}

impl DesktopHost {
    /// Initializes Per-Monitor V2 DPI awareness, locates the desktop embedding target,
    /// spawns one embedded window per monitor, and registers shell/power/input observers.
    pub fn new(config: DesktopHostConfig) -> Result<Self> {
        let _ = enable_per_monitor_dpi_awareness();
        // SAFETY: only returns the number of this thread.
        HOST_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Release);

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
            let target = probe_and_prepare_desktop()?;
            let mut monitors = enumerate_monitors()?;
            if let Some(ref only_dev) = config.target_monitor {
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

        // Windows sends the current value right after the registration.
        // SAFETY: Registering `observer_hwnd` for `GUID_ENERGY_SAVER_STATUS`; cleaned up via RAII guard.
        let energy_saver_guard = unsafe {
            RegisterPowerSettingNotification(
                windows::Win32::Foundation::HANDLE(observer_hwnd.raw().0),
                &GUID_ENERGY_SAVER_STATUS,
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
        let wake_hwnd = Arc::new(Mutex::new(Some(observer_hwnd.as_isize())));
        let mut host = Self {
            config,
            target,
            windows,
            monitors_cache,
            moved_behind_icons: 0,
            observer_hwnd,
            wake_hwnd,
            _observer_class: observer_class,
            _wts_guard: wts_guard,
            _power_guard: power_guard,
            _energy_saver_guard: energy_saver_guard,
            _synthetic_host: synthetic_host,
            flags,
            last_cursor: None,
            last_pause_states: Arc::new(HashMap::new()),
            manual_pause: false,
            capturing_wheel: false,
            last_app_rule_mute: false,
            last_window_mute: false,
            focused_app: None,
            frame_timer: FrameTimer::new(),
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

    /// How often windows had to be moved back behind the icons since the last call.
    pub fn take_moved_behind_icons(&mut self) -> u32 {
        std::mem::take(&mut self.moved_behind_icons)
    }

    /// Class names of the windows in front of the wallpaper window of `monitor`, nearest first.
    #[must_use]
    pub fn classes_in_front(&self, monitor: &str) -> Vec<String> {
        self.windows
            .iter()
            .find(|w| w.monitor().device_name == monitor)
            .map(|w| crate::embed::classes_in_front(w.hwnd()))
            .unwrap_or_default()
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

    /// Listens for the wheel only while `wanted`, so that mouse movement elsewhere does not wake
    /// the thread. Not for hosts that keep raw mouse input on for buttons.
    pub fn capture_wheel(&mut self, wanted: bool) {
        if wanted == self.capturing_wheel {
            return;
        }
        let changed = if wanted {
            register_raw_mouse_input(self.observer_hwnd.raw())
        } else {
            unregister_raw_mouse_input()
        };
        match changed {
            Ok(()) => self.capturing_wheel = wanted,
            Err(err) => tracing::warn!(error = %err, "could not change wheel capture"),
        }
    }

    /// Takes the wheel movement since the previous call (120 per notch).
    #[must_use]
    pub fn take_raw_wheel(&self) -> i32 {
        self.flags.raw_wheel.swap(0, Ordering::AcqRel)
    }

    /// Polls the current and latched primary-button state.
    #[must_use]
    pub fn poll_left_mouse_button(&self) -> (bool, bool) {
        crate::input::poll_left_mouse_button()
    }

    /// Drains hardware-latched primary mouse button `(downs, ups)` captured via `WM_INPUT`
    /// since the previous call so fast desktop clicks are never dropped or stolen by other apps.
    #[must_use]
    pub fn take_raw_left_button_events(&self) -> (u32, u32) {
        let downs = self.flags.raw_lbutton_downs.swap(0, Ordering::AcqRel);
        let ups = self.flags.raw_lbutton_ups.swap(0, Ordering::AcqRel);
        (downs, ups)
    }

    /// Returns a thread-safe closure that wakes [`Self::wait_for_events`] / [`Self::wait_for_frame`]
    /// immediately from background threads (e.g. SMTC push events).
    #[must_use]
    pub fn wake_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let hwnd_cell = Arc::clone(&self.wake_hwnd);
        Arc::new(move || {
            let Ok(guard) = hwnd_cell.lock() else {
                return;
            };
            let Some(raw) = *guard else {
                return;
            };
            // SAFETY: Holding `wake_hwnd`'s mutex synchronizes with `DesktopHost::drop`, which
            // locks it and sets `None` before destroying `observer_hwnd`, so `raw` stays valid
            // throughout this non-blocking `PostMessageW` call. `WM_NULL` is a no-op message
            // that immediately wakes `MsgWaitForMultipleObjectsEx`.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut std::ffi::c_void)),
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        })
    }

    /// Sleeps efficiently in the OS kernel until either a Win32 message arrives
    /// or `timeout_ms` elapses (zero busy-spinning when paused or pacing frames).
    pub fn wait_for_events(&self, timeout_ms: u32) {
        if self.user_change_pending() {
            return;
        }
        // SAFETY: Waiting on zero kernel handles with `QS_ALLINPUT` yields the CPU cleanly
        // until any message arrives in this thread's queue or `timeout_ms` expires.
        unsafe {
            let _ = MsgWaitForMultipleObjectsEx(None, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }

    /// Sleeps until `timeout` has passed or a Win32 message arrives, for pacing frames.
    ///
    /// [`Self::wait_for_events`] wakes on the next tick of the system timer, about every 15.6 ms,
    /// so frames paced with it arrive unevenly and motion stutters. This wakes on time.
    pub fn wait_for_frame(&self, timeout: Duration) {
        let timeout_ms = u32::try_from(timeout.as_micros().div_ceil(1000)).unwrap_or(u32::MAX - 1);
        let Some(timer) = self.frame_timer.as_ref().filter(|t| t.set(timeout)) else {
            self.wait_for_events(timeout_ms);
            return;
        };
        // SAFETY: One live timer handle; the millisecond timeout is only a backstop.
        unsafe {
            let _ = MsgWaitForMultipleObjectsEx(
                Some(&[timer.raw()]),
                timeout_ms.saturating_add(50),
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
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

        // The new desktop may not be there yet at `TaskbarCreated`, so lost windows are retried.
        if !self.config.synthetic_host
            && (self.flags.explorer_restarted.swap(false, Ordering::AcqRel)
                || (check_pause_now && !self.windows.iter().all(WallpaperWindow::exists)))
        {
            tracing::info!("Explorer restart detected; re-embedding monitors");
            if let Ok(new_target) = probe_and_prepare_desktop() {
                out.topology_diff = self.move_to_desktop(new_target);
                out.explorer_reattached = true;
                self.sync_monitors_cache();
            }
        } else if !self.config.synthetic_host
            // While Explorer is away there is no desktop to put them in: this waits for it.
            && self.windows.iter().all(WallpaperWindow::exists)
            && self.flags.display_changed.swap(false, Ordering::AcqRel)
        {
            out.topology_diff = self.reconcile_monitors()?;
            self.realign_windows();
        }

        if self.flags.cursor_dirty.swap(false, Ordering::AcqRel) {
            crate::input::sample_cursor_snapshot_into(&mut self.last_cursor, &self.monitors_cache);
            out.cursor = self.last_cursor.clone();
        }

        let power_dirty = self.flags.power_changed.swap(false, Ordering::AcqRel);
        if check_pause_now || power_dirty || self.user_change_pending() {
            self.refresh_pause_states();
            if !self.config.synthetic_host {
                // Explorer can move its desktop window after our `WM_DISPLAYCHANGE` was handled.
                self.realign_windows();
                for win in &self.windows {
                    if crate::embed::ensure_window_behind_icons(win.hwnd(), &self.target) {
                        self.moved_behind_icons += 1;
                    }
                }
            }
        }
        out.pause_states = Arc::clone(&self.last_pause_states);
        out.app_rule_mute = self.last_app_rule_mute;
        out.window_mute = self.last_window_mute;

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

    /// Puts every window into the desktop of a new `explorer.exe`. The windows that went away with
    /// the old one are made again, and are in the diff as removed and added: whatever drew into
    /// them has to start over in the new window.
    fn move_to_desktop(&mut self, target: DesktopEmbedTarget) -> MonitorTopologyDiff {
        self.target = target;
        let mut diff = MonitorTopologyDiff::default();
        for win in &mut self.windows {
            let monitor = win.monitor().clone();
            if win.exists() {
                if let Err(err) = win.reattach(monitor, &self.target) {
                    tracing::warn!(error = %err, "failed to reattach window after Explorer restart");
                }
                continue;
            }
            match WallpaperWindow::create_embedded(
                monitor.clone(),
                &self.target,
                self.config.composition_hint,
            ) {
                Ok(new) => {
                    *win = new;
                    diff.removed.push(monitor.device_name.clone());
                    diff.added.push(monitor);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "failed to replace window after Explorer restart");
                }
            }
        }
        diff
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

    /// Puts every window back over its monitor after the desktop origin moved. Monitors whose own
    /// bounds did not change are not part of a [`MonitorTopologyDiff`], but their windows move too.
    fn realign_windows(&mut self) {
        for win in &mut self.windows {
            match win.realign(&self.target) {
                Ok(true) => tracing::info!(
                    monitor = %win.monitor().device_name,
                    "desktop origin moved; realigned wallpaper window"
                ),
                Ok(false) => {}
                Err(err) => tracing::debug!(error = %err, "failed to realign wallpaper window"),
            }
        }
    }

    fn sync_monitors_cache(&mut self) {
        self.monitors_cache.clear();
        self.monitors_cache
            .extend(self.windows.iter().map(|w| w.monitor().clone()));
    }

    /// Pauses or resumes the wallpapers of this process for the user, from any thread.
    pub fn set_manual_pause(paused: bool) {
        MANUAL_PAUSE.store(paused, Ordering::Release);
        Self::wake_host_thread();
    }

    /// Replaces the rules that pause and mute the wallpapers of this process, from any thread.
    pub fn set_pause_policy(policy: PausePolicy) {
        *new_policy() = Some(policy);
        Self::wake_host_thread();
    }

    fn wake_host_thread() {
        let thread = HOST_THREAD.load(Ordering::Acquire);
        if thread != 0 {
            // SAFETY: posts an empty message to a thread by its number; the worst case is that
            // the thread is gone and the call fails.
            unsafe {
                let _ = PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Whether the user paused, resumed or changed the rules since the last evaluation.
    fn user_change_pending(&self) -> bool {
        MANUAL_PAUSE.load(Ordering::Acquire) != self.manual_pause || new_policy().is_some()
    }

    fn refresh_pause_states(&mut self) {
        if let Some(policy) = new_policy().take() {
            self.config.pause_policy = policy;
        }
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
        let mut signals = sample_live_pause_signals(locked, &ignored, query_fg_exe);
        if self.config.pause_policy.pause_on_focus {
            self.focused_app = sample_focused_app(&ignored, self.focused_app);
            signals.app_focused = self.focused_app.is_some();
        }
        let mut evaluated =
            evaluate_pause_states(&self.monitors_cache, &signals, &self.config.pause_policy);
        self.manual_pause = MANUAL_PAUSE.load(Ordering::Acquire);
        if self.manual_pause {
            for (_, reason) in &mut evaluated {
                *reason = PauseReason::Manual;
            }
        }
        self.last_app_rule_mute = evaluate_app_rule_mute(&signals, &self.config.pause_policy);
        self.last_window_mute = evaluate_window_mute(&signals, &self.config.pause_policy);

        let unchanged = evaluated.len() == self.last_pause_states.len()
            && evaluated
                .iter()
                .all(|(name, reason)| self.last_pause_states.get(name) == Some(reason));
        if !unchanged {
            for monitor in &self.monitors_cache {
                let Some(&(_, reason)) = evaluated
                    .iter()
                    .find(|(name, _)| *name == monitor.device_name)
                else {
                    continue;
                };
                if self.last_pause_states.get(&monitor.device_name) == Some(&reason) {
                    continue;
                }
                // The worker's stderr is `worker-last.log`.
                if let Some(window) = describe_covering_window(monitor.handle, reason, &ignored) {
                    eprintln!(
                        "paused on {}: {reason:?}, covered by {window}",
                        monitor.device_name
                    );
                }
            }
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
        // Disarm background wake callbacks and wait for any in-flight `PostMessageW`
        // to complete before destroying `observer_hwnd`.
        if let Ok(mut guard) = self.wake_hwnd.lock() {
            *guard = None;
        }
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
                    let mouse = decode_raw_mouse(lparam);
                    if mouse.wheel != 0 {
                        flags.raw_wheel.fetch_add(mouse.wheel, Ordering::AcqRel);
                    }
                    if mouse.left_down {
                        flags.raw_lbutton_downs.fetch_add(1, Ordering::AcqRel);
                    }
                    if mouse.left_up {
                        flags.raw_lbutton_ups.fetch_add(1, Ordering::AcqRel);
                    }
                }
                WM_POWERBROADCAST => {
                    if wparam.0 == PBT_POWERSETTINGCHANGE as usize && lparam.0 != 0 {
                        // SAFETY: For `PBT_POWERSETTINGCHANGE`, `lparam` points to a
                        // `POWERBROADCAST_SETTING` that is valid while the message is handled.
                        let setting = unsafe { &*(lparam.0 as *const POWERBROADCAST_SETTING) };
                        if setting.PowerSetting == GUID_ENERGY_SAVER_STATUS
                            && setting.DataLength as usize >= std::mem::size_of::<u32>()
                        {
                            // SAFETY: `Data` holds `DataLength` bytes, at least the four of the
                            // status, with no promise about their alignment.
                            let status = unsafe {
                                std::ptr::read_unaligned(setting.Data.as_ptr().cast::<u32>())
                            };
                            crate::pause::set_energy_saver_status(status);
                        }
                    }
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
    fn a_window_lost_with_its_desktop_is_made_again_in_the_next_one() {
        let mut host = DesktopHost::new(DesktopHostConfig {
            synthetic_host: true,
            ..DesktopHostConfig::default()
        })
        .expect("synthetic DesktopHost should initialize");
        let name = host.windows()[0].monitor().device_name.clone();

        // As when `explorer.exe` ends: Windows takes the wallpaper window along.
        host._synthetic_host = None;
        let ended = std::time::Instant::now();
        while host.windows()[0].exists() {
            assert!(ended.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }

        let desktop = Synthetic24h2Host::create(PixelRect::new(0, 0, 1280, 720)).expect("desktop");
        let diff = host.move_to_desktop(desktop.as_embed_target());
        let window = &host.windows()[0];
        assert!(window.exists());
        assert_eq!(
            window.inspect_live_state().parent,
            Some(desktop.parent_hwnd_isize())
        );
        assert_eq!(diff.added.len(), 1);
        assert_eq!(diff.added[0].device_name, name);
        assert_eq!(diff.removed, [name]);

        // A window that is still there is moved, and nothing has to start over.
        let hwnd = window.hwnd_isize();
        assert!(host.move_to_desktop(desktop.as_embed_target()).is_empty());
        assert_eq!(host.windows()[0].hwnd_isize(), hwnd);
    }
}
