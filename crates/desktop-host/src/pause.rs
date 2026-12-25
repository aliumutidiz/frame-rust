//! Power-efficiency pause/throttle detection: per-monitor fullscreen apps,
//! Windows Battery Saver, and locked desktop sessions.

#[cfg(windows)]
use std::collections::HashSet;
#[cfg(windows)]
use std::mem::size_of;

#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
#[cfg(windows)]
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
#[cfg(windows)]
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
#[cfg(windows)]
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::{
    QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow,
    GetLayeredWindowAttributes, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, LAYERED_WINDOW_ATTRIBUTES_FLAGS,
    LWA_ALPHA, SPI_GETSCREENSAVERRUNNING, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SystemParametersInfoW, WS_CAPTION, WS_DISABLED, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
#[cfg(windows)]
use windows::core::{BOOL, PWSTR};

use crate::monitor::{MonitorInfo, PixelRect};

/// Controls whether a fullscreen window pauses only its own monitor or all monitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullscreenPauseScope {
    /// Pause only the monitor covered by the fullscreen app (optimal for multi-monitor).
    PerMonitor,
    /// Pause every monitor whenever any display has a fullscreen app.
    AllMonitors,
}

/// Per-application foreground override behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRuleBehavior {
    /// Pause rendering while this `.exe` is in the foreground.
    Pause,
    /// Keep rendering active even when this `.exe` is maximized or fullscreen.
    KeepRunning,
    /// Keep rendering active but mute wallpaper audio while this `.exe` is focused.
    Mute,
}

/// Per-application foreground rule matched case-insensitively against the `.exe` basename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPauseRule {
    /// Lowercase `.exe` basename (e.g. `"chrome.exe"`, `"obs64.exe"`).
    pub exe_name: String,
    /// Behavior applied when this application is in the foreground.
    pub behavior: AppRuleBehavior,
}

/// Configuration for automatic rendering pause to minimize idle/gaming resource usage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PausePolicy {
    /// Pause when a fullscreen app covers the monitor(s).
    pub pause_on_fullscreen: bool,
    /// Pause when any normal application window is maximized on the monitor(s)
    /// (matches Wallpaper Engine's default "Other application maximized: Pause").
    pub pause_on_maximized: bool,
    /// Fullscreen / maximized pause scope.
    pub fullscreen_scope: FullscreenPauseScope,
    /// Pause rendering when Windows Battery Saver / Energy Saver is active.
    pub pause_on_battery_saver: bool,
    /// Pause rendering whenever running on laptop battery (`ACLineStatus == 0`).
    pub pause_on_battery: bool,
    /// Pause rendering when the user session is locked (`Win+L`).
    pub pause_on_session_lock: bool,
    /// Pixel tolerance when checking if a borderless window covers a monitor.
    pub fullscreen_tolerance_px: i32,
    /// Optional per-application foreground overrides (`Pause` / `KeepRunning` / `Mute`).
    pub app_rules: Vec<AppPauseRule>,
}

impl Default for PausePolicy {
    fn default() -> Self {
        Self {
            pause_on_fullscreen: true,
            pause_on_maximized: true,
            fullscreen_scope: FullscreenPauseScope::PerMonitor,
            pause_on_battery_saver: true,
            pause_on_battery: false,
            pause_on_session_lock: true,
            fullscreen_tolerance_px: 2,
            app_rules: Vec::new(),
        }
    }
}

impl PausePolicy {
    /// Disables all automatic pause triggers (useful for diagnostics and benchmarks).
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            pause_on_fullscreen: false,
            pause_on_maximized: false,
            fullscreen_scope: FullscreenPauseScope::PerMonitor,
            pause_on_battery_saver: false,
            pause_on_battery: false,
            pause_on_session_lock: false,
            fullscreen_tolerance_px: 2,
            app_rules: Vec::new(),
        }
    }
}

/// Reason a monitor is currently paused (or active).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// Not paused; actively rendering.
    Active,
    /// Windows session is locked.
    SessionLocked,
    /// Windows Battery Saver is enabled.
    BatterySaver,
    /// Laptop is running on battery power (`ACLineStatus == 0`).
    OnBattery,
    /// User-defined per-application rule requested pause for the foreground executable.
    AppRulePause,
    /// Exclusive D3D/presentation fullscreen app detected via `SHQueryUserNotificationState`.
    ExclusiveFullscreen,
    /// Foreground window covers this monitor's bounds (borderless fullscreen).
    BorderlessFullscreen,
    /// A visible non-shell window is maximized (`IsZoomed` or covers work area) on this monitor.
    MaximizedWindow,
}

impl PauseReason {
    /// Returns `true` if rendering should be paused.
    #[must_use]
    pub const fn is_paused(self) -> bool {
        !matches!(self, Self::Active)
    }
}

/// Pure-logic evaluator of pause state given snapshots of system signals.
#[derive(Debug, Clone)]
pub struct PauseSignals {
    /// Whether the Windows session is locked.
    pub session_locked: bool,
    /// Whether Windows Battery Saver is active.
    pub battery_saver_active: bool,
    /// Whether the system is running on laptop battery power (`ACLineStatus == 0`).
    pub on_battery_power: bool,
    /// Whether Windows reports global exclusive fullscreen (`QUNS_RUNNING_D3D_FULL_SCREEN` etc.).
    pub exclusive_fullscreen: bool,
    /// Optional foreground window `(HMONITOR as isize, window_rect)` if non-shell & uncloaked.
    pub foreground_window: Option<(isize, PixelRect)>,
    /// Lowercase `.exe` basename of the current foreground application window, if known.
    pub foreground_exe: Option<String>,
    /// Monitor handles (`HMONITOR as isize`) that currently host a visible maximized window.
    pub maximized_monitors: Vec<isize>,
}

fn match_foreground_rule(signals: &PauseSignals, policy: &PausePolicy) -> Option<AppRuleBehavior> {
    let fg_exe = signals.foreground_exe.as_deref()?;
    policy
        .app_rules
        .iter()
        .find(|r| r.exe_name.eq_ignore_ascii_case(fg_exe))
        .map(|r| r.behavior)
}

/// Returns `true` if a user-defined per-application rule requests muting audio for the current
/// foreground application.
#[must_use]
pub fn evaluate_app_rule_mute(signals: &PauseSignals, policy: &PausePolicy) -> bool {
    matches!(
        match_foreground_rule(signals, policy),
        Some(AppRuleBehavior::Mute)
    )
}

/// Evaluates per-monitor `PauseReason` from collected `PauseSignals` and `PausePolicy`.
#[must_use]
pub fn evaluate_pause_states(
    monitors: &[MonitorInfo],
    signals: &PauseSignals,
    policy: &PausePolicy,
) -> Vec<(String, PauseReason)> {
    evaluate_pause_states_with_fullscreen(monitors, signals, policy, &[])
}

/// The same policy evaluator with extra visible fullscreen monitors reported by Hyprland.
pub(crate) fn evaluate_pause_states_with_fullscreen(
    monitors: &[MonitorInfo],
    signals: &PauseSignals,
    policy: &PausePolicy,
    fullscreen_monitors: &[isize],
) -> Vec<(String, PauseReason)> {
    if policy.pause_on_session_lock && signals.session_locked {
        return monitors
            .iter()
            .map(|m| (m.device_name.clone(), PauseReason::SessionLocked))
            .collect();
    }

    if policy.pause_on_battery_saver && signals.battery_saver_active {
        return monitors
            .iter()
            .map(|m| (m.device_name.clone(), PauseReason::BatterySaver))
            .collect();
    }

    if policy.pause_on_battery && signals.on_battery_power {
        return monitors
            .iter()
            .map(|m| (m.device_name.clone(), PauseReason::OnBattery))
            .collect();
    }

    let fg_rule = match_foreground_rule(signals, policy);
    if matches!(fg_rule, Some(AppRuleBehavior::Pause)) {
        return monitors
            .iter()
            .map(|m| (m.device_name.clone(), PauseReason::AppRulePause))
            .collect();
    }
    let keep_running_fg_mon = if matches!(fg_rule, Some(AppRuleBehavior::KeepRunning)) {
        signals.foreground_window.map(|(hmon, _)| hmon)
    } else {
        None
    };

    let covers_monitor = |m: &MonitorInfo| {
        fullscreen_monitors.contains(&m.handle)
            || signals.foreground_window.is_some_and(|(fg_mon, fg_rect)| {
                fg_mon == m.handle
                    && m.bounds
                        .is_covered_by(fg_rect, policy.fullscreen_tolerance_px)
            })
    };
    let any_borderless = policy.pause_on_fullscreen
        && (fullscreen_monitors
            .iter()
            .any(|h| Some(*h) != keep_running_fg_mon)
            || (keep_running_fg_mon.is_none() && monitors.iter().any(covers_monitor)));
    let any_maximized = policy.pause_on_maximized
        && signals
            .maximized_monitors
            .iter()
            .any(|h| Some(*h) != keep_running_fg_mon);

    monitors
        .iter()
        .map(|m| {
            let fg_keep_here = keep_running_fg_mon == Some(m.handle);
            let reason = if fg_keep_here {
                PauseReason::Active
            } else if policy.pause_on_fullscreen
                && signals.exclusive_fullscreen
                && keep_running_fg_mon.is_none()
            {
                match policy.fullscreen_scope {
                    FullscreenPauseScope::AllMonitors => PauseReason::ExclusiveFullscreen,
                    FullscreenPauseScope::PerMonitor => {
                        if let Some((fg_mon, _)) = signals.foreground_window {
                            if fg_mon == m.handle {
                                PauseReason::ExclusiveFullscreen
                            } else {
                                PauseReason::Active
                            }
                        } else {
                            PauseReason::ExclusiveFullscreen
                        }
                    }
                }
            } else if any_borderless {
                match policy.fullscreen_scope {
                    FullscreenPauseScope::AllMonitors => PauseReason::BorderlessFullscreen,
                    FullscreenPauseScope::PerMonitor => {
                        if covers_monitor(m) {
                            PauseReason::BorderlessFullscreen
                        } else if policy.pause_on_maximized
                            && signals.maximized_monitors.contains(&m.handle)
                        {
                            PauseReason::MaximizedWindow
                        } else {
                            PauseReason::Active
                        }
                    }
                }
            } else if any_maximized {
                match policy.fullscreen_scope {
                    FullscreenPauseScope::AllMonitors => PauseReason::MaximizedWindow,
                    FullscreenPauseScope::PerMonitor => {
                        if signals.maximized_monitors.contains(&m.handle) {
                            PauseReason::MaximizedWindow
                        } else {
                            PauseReason::Active
                        }
                    }
                }
            } else {
                PauseReason::Active
            };
            (m.device_name.clone(), reason)
        })
        .collect()
}

#[cfg(windows)]
fn query_power_flags() -> (bool, bool) {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is valid writable memory for `GetSystemPowerStatus`.
    if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
        // `SystemStatusFlag == 1` = Battery Saver ON; `ACLineStatus == 0` = Offline (battery).
        return (status.SystemStatusFlag == 1, status.ACLineStatus == 0);
    }
    (false, false)
}

/// Queries live Windows Battery Saver status via `GetSystemPowerStatus`.
#[must_use]
#[cfg(windows)]
pub fn query_battery_saver_active() -> bool {
    query_power_flags().0
}

/// Queries whether the system is currently running on laptop battery power (`ACLineStatus == 0`).
#[must_use]
#[cfg(windows)]
pub fn query_on_battery_power() -> bool {
    query_power_flags().1
}

/// RAII wrapper around a Win32 process `HANDLE` ensuring `CloseHandle` runs on drop.
#[cfg(windows)]
struct OwnedProcessHandle(HANDLE);

#[cfg(windows)]
impl Drop for OwnedProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was opened via `OpenProcess` and is owned exclusively here.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn query_hwnd_exe_basename(hwnd: HWND) -> Option<String> {
    use std::cell::RefCell;
    thread_local! {
        static LAST_FG_EXE: RefCell<(u32, Option<String>)> = const { RefCell::new((0, None)) };
    }

    let mut pid: u32 = 0;
    // SAFETY: `GetWindowThreadProcessId` writes the owning process ID into `pid`.
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }
    if let Some(cached) = LAST_FG_EXE.with(|cell| {
        let guard = cell.borrow();
        (guard.0 == pid).then(|| guard.1.clone())
    }) {
        return cached;
    }
    // SAFETY: Requesting read-only limited process info (`PROCESS_QUERY_LIMITED_INFORMATION`).
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .ok()
        .map(OwnedProcessHandle)?;

    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is valid writable UTF-16 memory of length `len` for `QueryFullProcessImageNameW`.
    unsafe {
        QueryFullProcessImageNameW(
            handle.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let base = full.rsplit(['\\', '/']).next()?.trim();
    let resolved = (!base.is_empty()).then(|| base.to_ascii_lowercase());
    LAST_FG_EXE.with(|cell| {
        *cell.borrow_mut() = (pid, resolved.clone());
    });
    resolved
}

/// Collects live fullscreen + power signals from Win32/DWM, ignoring Explorer desktop
/// windows and any window handles in `ignored_hwnds` (our own wallpaper/observer windows).
#[must_use]
#[cfg(windows)]
pub fn sample_live_pause_signals(
    session_locked: bool,
    ignored_hwnds: &HashSet<isize>,
    query_foreground_exe: bool,
) -> PauseSignals {
    let (battery_saver_active, on_battery_power) = query_power_flags();
    let exclusive_fullscreen = query_exclusive_fullscreen();
    let (foreground_window, foreground_exe) =
        sample_foreground_window(ignored_hwnds, query_foreground_exe);
    let maximized_monitors = sample_covered_monitors(ignored_hwnds, false);

    PauseSignals {
        session_locked,
        battery_saver_active,
        on_battery_power,
        exclusive_fullscreen,
        foreground_window,
        foreground_exe,
        maximized_monitors,
    }
}

#[cfg(windows)]
fn query_exclusive_fullscreen() -> bool {
    // SAFETY: `SHQueryUserNotificationState` is a pure read-only Shell query.
    // Intentionally excludes `QUNS_BUSY` (which produces false positives on Windows 11
    // non-fullscreen/background states); borderless fullscreen is handled per-monitor
    // via `DWMWA_EXTENDED_FRAME_BOUNDS`.
    unsafe { SHQueryUserNotificationState() }
        .is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE)
}

/// Whether an application is fullscreen on any display, also one without the focus: a film on the
/// second display, or a game played with a controller. The lock screen and a screensaver do not
/// count, nor does a maximized window on a display without a taskbar.
#[must_use]
#[cfg(windows)]
pub fn fullscreen_app_open() -> bool {
    !screensaver_running()
        && (query_exclusive_fullscreen()
            || !sample_covered_monitors(&HashSet::new(), true).is_empty())
}

#[cfg(windows)]
fn screensaver_running() -> bool {
    let mut running = BOOL(0);
    // SAFETY: the action writes one `BOOL` to the pointer, which is valid for the call.
    let queried = unsafe {
        SystemParametersInfoW(
            SPI_GETSCREENSAVERRUNNING,
            0,
            Some(std::ptr::from_mut(&mut running).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    queried.is_ok() && running.as_bool()
}

#[cfg(windows)]
fn is_shell_or_desktop_class_utf16(cls: &[u16]) -> bool {
    const NAMES: &[&[u8]] = &[
        b"Progman",
        b"WorkerW",
        b"SHELLDLL_DefView",
        b"Shell_TrayWnd",
        b"Shell_SecondaryTrayWnd",
        b"DummyDWMListenerWindow",
        b"EdgeUiInputTopWndClass",
        b"MultitaskingViewFrame",
        b"Windows.UI.Core.CoreWindow",
        b"XamlExplorerHostIslandWindow",
        b"Xaml_WindowedPopupClass",
        b"TopLevelWindowForOverflowXamlIsland",
        b"ForegroundStaging",
        b"SysDragImage",
        b"Shell_InputSwitchTopLevelWindow",
        b"ApplicationManager_DesktopShellWindow",
        b"Windows.UI.Input.InputSite.WindowClass",
        b"TaskListThumbnailWnd",
        b"NativeHWNDHost",
        b"Ghost",
    ];
    NAMES.iter().any(|&name| {
        cls.len() == name.len()
            && cls
                .iter()
                .zip(name.iter())
                .all(|(&u, &b)| u == u16::from(b))
    })
}

#[cfg(windows)]
fn query_window_dwm_bounds(hwnd: HWND) -> Option<PixelRect> {
    let mut rect = RECT::default();
    // SAFETY: Querying `DWMWA_EXTENDED_FRAME_BOUNDS` into `RECT`.
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            std::ptr::from_mut(&mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !dwm_ok {
        // SAFETY: Fallback to `GetWindowRect` if DWM bounds unavailable.
        unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    }
    Some(PixelRect::from(rect))
}

#[cfg(windows)]
fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: Querying 4-byte `DWMWA_CLOAKED` attribute on `hwnd`.
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            std::ptr::from_mut(&mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    res.is_ok() && cloaked != 0
}

/// Tool, no-activate and click-through windows are desktop replacements, docks and overlays rather
/// than applications, so covering a monitor must not count as maximized or fullscreen.
#[cfg(windows)]
const fn is_overlay_tool_style(ex_style: u32) -> bool {
    (ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0)) != 0
}

/// Monitors covered by an application window: their work area, or with `fullscreen_only` the whole
/// monitor by a window that is not just maximized.
#[cfg(windows)]
fn sample_covered_monitors(ignored_hwnds: &HashSet<isize>, fullscreen_only: bool) -> Vec<isize> {
    struct EnumCtx<'a> {
        ignored: &'a HashSet<isize>,
        fullscreen_only: bool,
        monitors: Vec<isize>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `EnumCtx` alive for the synchronous `EnumWindows` call.
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx<'_>) };
        if hwnd.0.is_null() || ctx.ignored.contains(&(hwnd.0 as isize)) {
            return BOOL(1);
        }

        // SAFETY: Read-only window visibility and minimized state checks.
        let visible_and_open =
            unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
        if !visible_and_open {
            return BOOL(1);
        }

        // SAFETY: Read-only style & owner queries on valid top-level `hwnd`.
        // Checked BEFORE `is_window_cloaked` (DWM LPC round-trip) and `GetClassNameW` so
        // tool windows, overlays, and owned popups are rejected cheaply.
        let (style, ex_style, has_owner) = unsafe {
            let s = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
            (s, ex, !owner.0.is_null())
        };
        // Ignore disabled windows, owned popups/drag ghosts, and tool/no-activate/click-through overlays
        // (even if Windows reports `IsZoomed` on a full-monitor Snap/overlay host).
        if (style & WS_DISABLED.0) != 0
            || has_owner
            || is_overlay_tool_style(ex_style)
            || is_window_cloaked(hwnd)
        {
            return BOOL(1);
        }

        let mut cls_buf = [0u16; 128];
        // SAFETY: `cls_buf` is valid writable UTF-16 memory.
        let len = unsafe { GetClassNameW(hwnd, &mut cls_buf) } as usize;
        if is_shell_or_desktop_class_utf16(&cls_buf[..len]) {
            return BOOL(1);
        }
        // Ignore invisible/nearly-transparent layered overlays (e.g., Windows 11 Snap Assist / drag host).
        if (ex_style & WS_EX_LAYERED.0) != 0 {
            let mut alpha: u8 = 255;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            // SAFETY: Valid writable out-pointers for `GetLayeredWindowAttributes`.
            if unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)) }
                .is_ok()
                && (flags.0 & LWA_ALPHA.0) != 0
                && alpha < 16
            {
                return BOOL(1);
            }
        }

        let Some(rect) = query_window_dwm_bounds(hwnd) else {
            return BOOL(1);
        };
        if rect.width() < 200 || rect.height() < 200 {
            return BOOL(1);
        }

        // SAFETY: Query monitor hosting this window.
        let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if hmon.0.is_null() {
            return BOOL(1);
        }

        // Verify the window actually covers the monitor's work area (with a 6px border tolerance)
        // even when `IsZoomed` is true — prevents false pauses while dragging/snapping or on
        // partially restored windows.
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `mi.cbSize` is initialized to `size_of::<MONITORINFO>()`.
        let covers = if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
            let work = PixelRect::from(mi.rcWork);
            let zoomed = unsafe {
                // SAFETY: Read-only Win32 maximized state query on valid top-level `hwnd`.
                IsZoomed(hwnd).as_bool()
            };
            if ctx.fullscreen_only {
                // Without a taskbar a maximized window covers everything too, but it keeps the
                // title bar style that fullscreen windows drop.
                let only_maximized = zoomed && (style & WS_CAPTION.0) == WS_CAPTION.0;
                !only_maximized && PixelRect::from(mi.rcMonitor).is_covered_by(rect, 2)
            } else if zoomed {
                work.is_covered_by(rect, 12)
            } else {
                work.is_covered_by(rect, 4)
            }
        } else {
            false
        };

        if covers {
            let h = hmon.0 as isize;
            if !ctx.monitors.contains(&h) {
                ctx.monitors.push(h);
            }
        }
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        ignored: ignored_hwnds,
        fullscreen_only,
        monitors: Vec::new(),
    };
    // SAFETY: `ctx` lives on the stack for the duration of synchronous `EnumWindows`.
    let _ = unsafe { EnumWindows(Some(enum_cb), LPARAM((&raw mut ctx) as isize)) };
    ctx.monitors
}

#[cfg(windows)]
fn sample_foreground_window(
    ignored_hwnds: &HashSet<isize>,
    query_exe: bool,
) -> (Option<(isize, PixelRect)>, Option<String>) {
    // SAFETY: `GetForegroundWindow` returns the current foreground HWND or null.
    let fg: HWND = unsafe { GetForegroundWindow() };
    if fg.0.is_null() || ignored_hwnds.contains(&(fg.0 as isize)) {
        return (None, None);
    }

    // SAFETY: Checking visibility and minimized state on valid `fg`.
    unsafe {
        if !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return (None, None);
        }
    }

    // Ignore cloaked UWP/background windows.
    let mut cloaked: u32 = 0;
    // SAFETY: Querying 4-byte `DWMWA_CLOAKED` attribute on `fg`.
    let cloaked_res = unsafe {
        DwmGetWindowAttribute(
            fg,
            DWMWA_CLOAKED,
            std::ptr::from_mut(&mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    if cloaked_res.is_ok() && cloaked != 0 {
        return (None, None);
    }

    // Ignore Explorer shell desktop windows (`Progman`, `WorkerW`, `SHELLDLL_DefView`, taskbar).
    let mut cls_buf = [0u16; 128];
    // SAFETY: `cls_buf` is valid writable UTF-16 memory.
    let len = unsafe { GetClassNameW(fg, &mut cls_buf) } as usize;
    let cls = String::from_utf16_lossy(&cls_buf[..len]);
    if matches!(
        cls.as_str(),
        "Progman" | "WorkerW" | "SHELLDLL_DefView" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) {
        return (None, None);
    }

    let fg_exe = if query_exe {
        query_hwnd_exe_basename(fg)
    } else {
        None
    };

    // Desktop replacements (e.g. rustyfiles) put a monitor-sized tool window in the foreground when
    // the desktop is clicked. Keep the exe name so per-application rules still match it.
    // SAFETY: Read-only extended style query on valid `fg`.
    if is_overlay_tool_style(unsafe { GetWindowLongPtrW(fg, GWL_EXSTYLE) } as u32) {
        return (None, fg_exe);
    }

    // Prefer DWM extended frame bounds (accurate without invisible drop-shadow borders).
    let mut rect = RECT::default();
    // SAFETY: Querying `DWMWA_EXTENDED_FRAME_BOUNDS` into `RECT`.
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            fg,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            std::ptr::from_mut(&mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !dwm_ok {
        // SAFETY: Fallback to `GetWindowRect` if DWM bounds unavailable.
        if unsafe { GetWindowRect(fg, &mut rect) }.is_err() {
            return (None, fg_exe);
        }
    }

    // SAFETY: Finding which monitor contains `fg`.
    let hmon = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) };
    if hmon.0.is_null() {
        return (None, fg_exe);
    }

    (Some((hmon.0 as isize, PixelRect::from(rect))), fg_exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(name: &str, handle: isize, rect: PixelRect) -> MonitorInfo {
        MonitorInfo {
            device_name: name.to_string(),
            handle,
            bounds: rect,
            work_area: rect,
            dpi_x: 96,
            dpi_y: 96,
            is_primary: handle == 1,
        }
    }

    #[test]
    fn per_monitor_borderless_pauses_only_covered_display() {
        let monitors = vec![
            mon("DISPLAY1", 1, PixelRect::new(0, 0, 1920, 1080)),
            mon("DISPLAY2", 2, PixelRect::new(1920, 0, 3840, 1080)),
        ];
        let signals = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            on_battery_power: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(0, 0, 1920, 1080))),
            foreground_exe: None,
            maximized_monitors: vec![],
        };
        let states = evaluate_pause_states(&monitors, &signals, &PausePolicy::default());
        assert_eq!(states[0].1, PauseReason::BorderlessFullscreen);
        assert_eq!(states[1].1, PauseReason::Active);
    }

    #[test]
    fn per_monitor_maximized_window_pauses_only_that_monitor() {
        let monitors = vec![
            mon("DISPLAY1", 1, PixelRect::new(0, 0, 1920, 1080)),
            mon("DISPLAY2", 2, PixelRect::new(1920, 0, 3840, 1080)),
        ];
        let signals = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            on_battery_power: false,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![1],
        };
        let states = evaluate_pause_states(&monitors, &signals, &PausePolicy::default());
        assert_eq!(states[0].1, PauseReason::MaximizedWindow);
        assert_eq!(states[1].1, PauseReason::Active);

        let all_policy = PausePolicy {
            fullscreen_scope: FullscreenPauseScope::AllMonitors,
            ..PausePolicy::default()
        };
        let all_states = evaluate_pause_states(&monitors, &signals, &all_policy);
        assert!(
            all_states
                .iter()
                .all(|(_, r)| *r == PauseReason::MaximizedWindow)
        );
    }

    #[cfg(windows)]
    #[test]
    fn overlay_tool_styles_are_not_application_windows() {
        // Extended styles seen on rustyfiles' desktop window and on a maximized Chromium window.
        assert!(is_overlay_tool_style(0x0020_0080));
        assert!(!is_overlay_tool_style(0x0028_0100));
        assert!(is_overlay_tool_style(WS_EX_NOACTIVATE.0));
        assert!(is_overlay_tool_style(WS_EX_TRANSPARENT.0));
        assert!(!is_overlay_tool_style(0));
    }

    #[test]
    fn battery_saver_on_battery_and_session_lock_pause_all_monitors() {
        let monitors = vec![
            mon("DISPLAY1", 1, PixelRect::new(0, 0, 1920, 1080)),
            mon("DISPLAY2", 2, PixelRect::new(1920, 0, 3840, 1080)),
        ];
        let battery = PauseSignals {
            session_locked: false,
            battery_saver_active: true,
            on_battery_power: false,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![],
        };
        let states = evaluate_pause_states(&monitors, &battery, &PausePolicy::default());
        assert!(states.iter().all(|(_, r)| *r == PauseReason::BatterySaver));

        let on_batt_signals = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            on_battery_power: true,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![],
        };
        let batt_policy = PausePolicy {
            pause_on_battery: true,
            ..PausePolicy::default()
        };
        let batt_states = evaluate_pause_states(&monitors, &on_batt_signals, &batt_policy);
        assert!(
            batt_states
                .iter()
                .all(|(_, r)| *r == PauseReason::OnBattery)
        );

        let locked = PauseSignals {
            session_locked: true,
            battery_saver_active: false,
            on_battery_power: false,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![],
        };
        let states = evaluate_pause_states(&monitors, &locked, &PausePolicy::default());
        assert!(states.iter().all(|(_, r)| *r == PauseReason::SessionLocked));
    }

    #[test]
    fn app_rules_support_pause_keep_running_and_mute() {
        let monitors = vec![mon("DISPLAY1", 1, PixelRect::new(0, 0, 1920, 1080))];
        let policy = PausePolicy {
            app_rules: vec![
                AppPauseRule {
                    exe_name: "obs64.exe".to_string(),
                    behavior: AppRuleBehavior::Pause,
                },
                AppPauseRule {
                    exe_name: "chrome.exe".to_string(),
                    behavior: AppRuleBehavior::KeepRunning,
                },
                AppPauseRule {
                    exe_name: "vlc.exe".to_string(),
                    behavior: AppRuleBehavior::Mute,
                },
            ],
            ..PausePolicy::default()
        };

        let obs = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            on_battery_power: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(100, 100, 800, 600))),
            foreground_exe: Some("obs64.exe".to_string()),
            maximized_monitors: vec![],
        };
        assert_eq!(
            evaluate_pause_states(&monitors, &obs, &policy)[0].1,
            PauseReason::AppRulePause
        );
        assert!(!evaluate_app_rule_mute(&obs, &policy));

        let chrome_max = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            on_battery_power: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(0, 0, 1920, 1080))),
            foreground_exe: Some("chrome.exe".to_string()),
            maximized_monitors: vec![1],
        };
        assert_eq!(
            evaluate_pause_states(&monitors, &chrome_max, &policy)[0].1,
            PauseReason::Active
        );

        let vlc = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            on_battery_power: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(100, 100, 900, 600))),
            foreground_exe: Some("vlc.exe".to_string()),
            maximized_monitors: vec![],
        };
        assert_eq!(
            evaluate_pause_states(&monitors, &vlc, &policy)[0].1,
            PauseReason::Active
        );
        assert!(evaluate_app_rule_mute(&vlc, &policy));
    }
}
