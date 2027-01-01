//! Power-efficiency pause/throttle detection: per-monitor fullscreen apps,
//! Windows Battery Saver, and locked desktop sessions.

#[cfg(windows)]
use std::collections::HashSet;
#[cfg(windows)]
use std::mem::size_of;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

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
    EnumWindows, FindWindowExW, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
    GetForegroundWindow, GetLayeredWindowAttributes, GetShellWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed,
    LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, WS_CAPTION, WS_DISABLED, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
#[cfg(windows)]
use windows::core::{BOOL, PWSTR, w};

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
    /// Pause rendering when Windows Battery Saver is active.
    pub pause_on_battery_saver: bool,
    /// Pause rendering while Windows 11's Energy Saver is on. Off unless asked for: Windows turns
    /// it on by itself on a low battery, and many people leave it on (#244).
    pub pause_on_energy_saver: bool,
    /// Pause rendering whenever running on laptop battery (`ACLineStatus == 0`).
    pub pause_on_battery: bool,
    /// Pause rendering when the user session is locked (`Win+L`).
    pub pause_on_session_lock: bool,
    /// Pause every monitor while an application has the focus, however small its window is.
    pub pause_on_focus: bool,
    /// Silence the wallpaper while any monitor shows a fullscreen window, also when the wallpaper
    /// itself is on another monitor and keeps moving.
    pub mute_on_fullscreen: bool,
    /// The same for a maximized window.
    pub mute_on_maximized: bool,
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
            pause_on_energy_saver: false,
            pause_on_battery: false,
            pause_on_session_lock: true,
            pause_on_focus: false,
            mute_on_fullscreen: false,
            mute_on_maximized: false,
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
            pause_on_energy_saver: false,
            pause_on_battery: false,
            pause_on_session_lock: false,
            pause_on_focus: false,
            mute_on_fullscreen: false,
            mute_on_maximized: false,
            fullscreen_tolerance_px: 2,
            app_rules: Vec::new(),
        }
    }
}

/// The rules that replace those of the running host, until it takes them.
pub(crate) fn new_policy() -> MutexGuard<'static, Option<PausePolicy>> {
    static NEW_POLICY: Mutex<Option<PausePolicy>> = Mutex::new(None);
    NEW_POLICY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reason a monitor is currently paused (or active).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    /// Not paused; actively rendering.
    Active,
    /// Paused explicitly by the wallpaper manager.
    Manual,
    /// Windows session is locked.
    SessionLocked,
    /// Windows Battery Saver is enabled.
    BatterySaver,
    /// Windows 11 Energy Saver is enabled (#297).
    EnergySaver,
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
    /// An application has the focus and the policy pauses for any.
    AppFocused,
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
    /// Windows 11's Energy Saver is on (Windows only).
    pub energy_saver_active: bool,
    /// Whether the system is running on laptop battery power (`ACLineStatus == 0`).
    pub on_battery_power: bool,
    /// Whether the system reports having a battery (`BatteryFlag` neither `NoSystemBattery` nor `Unknown`).
    pub has_battery: bool,
    /// Whether Windows reports global exclusive fullscreen (`QUNS_RUNNING_D3D_FULL_SCREEN` etc.).
    pub exclusive_fullscreen: bool,
    /// Optional foreground window `(HMONITOR as isize, window_rect)` if non-shell & uncloaked.
    pub foreground_window: Option<(isize, PixelRect)>,
    /// Lowercase `.exe` basename of the current foreground application window, if known.
    pub foreground_exe: Option<String>,
    /// Monitor handles (`HMONITOR as isize`) that currently host a visible maximized window.
    pub maximized_monitors: Vec<isize>,
    /// Monitors with a visible fullscreen window, whether or not it has the focus. They are in
    /// `maximized_monitors` as well.
    pub fullscreen_monitors: Vec<isize>,
    /// The user works in an application, not on the desktop. Only looked up for
    /// [`PausePolicy::pause_on_focus`].
    pub app_focused: bool,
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

/// Returns `true` if a fullscreen or maximized window on any monitor asks for silence. The one of
/// an application with a `KeepRunning` rule does not count while it has the focus.
#[must_use]
pub fn evaluate_window_mute(signals: &PauseSignals, policy: &PausePolicy) -> bool {
    let keeps_running = matches!(
        match_foreground_rule(signals, policy),
        Some(AppRuleBehavior::KeepRunning)
    );
    let exempt = signals
        .foreground_window
        .filter(|_| keeps_running)
        .map(|(monitor, _)| monitor);
    let any = |monitors: &[isize]| monitors.iter().any(|m| Some(*m) != exempt);
    policy.mute_on_fullscreen
        && (signals.exclusive_fullscreen && !keeps_running || any(&signals.fullscreen_monitors))
        || policy.mute_on_maximized && any(&signals.maximized_monitors)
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

    // Windows 11 26xxx can report `ENERGY_SAVER_STATUS != 0` even on a laptop plugged into AC
    // power (`ACLineStatus == 1`), silently freezing wallpapers (#297). Only pause for Energy
    // Saver while running on battery, or on battery-less desktop PCs where the user explicitly
    // opted into `pause_on_energy_saver`.
    if policy.pause_on_energy_saver
        && signals.energy_saver_active
        && (signals.on_battery_power || !signals.has_battery)
    {
        return monitors
            .iter()
            .map(|m| (m.device_name.clone(), PauseReason::EnergySaver))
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

    let paused_by_focus = policy.pause_on_focus
        && signals.app_focused
        && !matches!(fg_rule, Some(AppRuleBehavior::KeepRunning));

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
            || (keep_running_fg_mon.is_none() && monitors.iter().any(covers_monitor))
            // A worker knows only its own monitors, but these are of all.
            || (policy.fullscreen_scope == FullscreenPauseScope::AllMonitors
                && signals
                    .fullscreen_monitors
                    .iter()
                    .any(|h| Some(*h) != keep_running_fg_mon)));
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
            let reason = if reason == PauseReason::Active && paused_by_focus {
                PauseReason::AppFocused
            } else {
                reason
            };
            (m.device_name.clone(), reason)
        })
        .collect()
}

/// Set while Windows 11's Energy Saver is on. Since 24H2 it has its own notification, and
/// `GetSystemPowerStatus` only speaks of the older battery saver (#223).
#[cfg(windows)]
static ENERGY_SAVER: AtomicBool = AtomicBool::new(false);

/// Records what Windows last said about Energy Saver: an `ENERGY_SAVER_STATUS`, where 0 is off.
/// Its "standard" value is what the Quick Settings switch gives, so it counts as on.
#[cfg(windows)]
pub(crate) fn set_energy_saver_status(status: u32) {
    ENERGY_SAVER.store(status != 0, Ordering::Release);
}

#[cfg(any(windows, test))]
const fn power_flags_from_status(
    system_status_flag: u8,
    ac_line_status: u8,
    battery_flag: u8,
) -> (bool, bool, bool) {
    // `SystemStatusFlag == 1` = legacy Battery Saver ON;
    // `ACLineStatus == 0` = Offline (on battery);
    // `BatteryFlag`: bit 128 (`0x80`) = no system battery, `255` = unknown.
    let battery_saver = system_status_flag == 1;
    let on_battery = ac_line_status == 0;
    let has_battery = battery_flag != 255 && (battery_flag & 128) == 0;
    (battery_saver, on_battery, has_battery)
}

#[cfg(windows)]
fn query_power_flags() -> (bool, bool, bool) {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is valid writable memory for `GetSystemPowerStatus`.
    if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
        return power_flags_from_status(
            status.SystemStatusFlag,
            status.ACLineStatus,
            status.BatteryFlag,
        );
    }
    (false, false, false)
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
    let (battery_saver_active, on_battery_power, has_battery) = query_power_flags();

    // SAFETY: `SHQueryUserNotificationState` is a pure read-only Shell query.
    // Intentionally excludes `QUNS_BUSY` (which produces false positives on Windows 11
    // non-fullscreen/background states); borderless fullscreen is handled per-monitor
    // via `DWMWA_EXTENDED_FRAME_BOUNDS` below.
    let exclusive_fullscreen = unsafe { SHQueryUserNotificationState() }.is_ok_and(|state| {
        state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE
    });

    let (foreground_window, foreground_exe) =
        sample_foreground_window(ignored_hwnds, query_foreground_exe);
    let mut maximized_monitors: Vec<isize> = Vec::new();
    let mut fullscreen_monitors: Vec<isize> = Vec::new();
    for window in sample_maximized_windows(ignored_hwnds) {
        if !maximized_monitors.contains(&window.monitor) {
            maximized_monitors.push(window.monitor);
        }
        if window.fullscreen && !fullscreen_monitors.contains(&window.monitor) {
            fullscreen_monitors.push(window.monitor);
        }
    }

    PauseSignals {
        session_locked,
        battery_saver_active,
        energy_saver_active: ENERGY_SAVER.load(Ordering::Acquire),
        on_battery_power,
        has_battery,
        exclusive_fullscreen,
        foreground_window,
        foreground_exe,
        maximized_monitors,
        fullscreen_monitors,
        app_focused: false,
    }
}

/// Where the window in front is, if it is an application's: not the desktop, a part of the shell or
/// an overlay such as the one of the Snipping Tool, and not one that is hidden by now.
#[cfg(windows)]
#[must_use]
pub fn application_in_front() -> Option<PixelRect> {
    // SAFETY: `GetForegroundWindow` returns the current foreground HWND or null.
    let front = unsafe { GetForegroundWindow() };
    if front.0.is_null() || !is_on_screen(front) || is_window_cloaked(front) {
        return None;
    }
    let mut class = [0u16; 128];
    // SAFETY: `class` is valid writable UTF-16 memory.
    let length = unsafe { GetClassNameW(front, &mut class) }.max(0) as usize;
    // SAFETY: Read-only extended style query.
    let style = unsafe { GetWindowLongPtrW(front, GWL_EXSTYLE) } as u32;
    if is_shell_or_desktop_class_utf16(&class[..length]) || is_overlay_tool_style(style) {
        return None;
    }
    query_window_dwm_bounds(front)
}

/// The window of the application the user works in, or `None` on the desktop.
///
/// The taskbar, the Start menu and other parts of the shell take the focus for a moment without
/// anyone leaving the application, so `previous` stays the answer until its window is gone.
#[cfg(windows)]
#[must_use]
pub fn sample_focused_app(
    ignored_hwnds: &HashSet<isize>,
    previous: Option<isize>,
) -> Option<isize> {
    // SAFETY: `GetForegroundWindow` returns the current foreground HWND or null.
    let fg = unsafe { GetForegroundWindow() };
    let focus = if fg.0.is_null() || !is_on_screen(fg) {
        Focus::Shell
    } else if ignored_hwnds.contains(&(fg.0 as isize)) {
        Focus::Desktop
    } else {
        let mut class = [0u16; 128];
        // SAFETY: `class` is valid writable UTF-16 memory.
        let len = unsafe { GetClassNameW(fg, &mut class) }.max(0) as usize;
        // SAFETY: Read-only extended style query on valid `fg`.
        let overlay = is_overlay_tool_style(unsafe { GetWindowLongPtrW(fg, GWL_EXSTYLE) } as u32);
        focus_of(
            &String::from_utf16_lossy(&class[..len]),
            query_hwnd_exe_basename(fg).as_deref(),
            overlay,
        )
    };
    match focus {
        Focus::App => Some(fg.0 as isize),
        Focus::Desktop => None,
        Focus::Shell => previous.filter(|hwnd| is_on_screen(HWND(*hwnd as *mut _))),
    }
}

/// What has the focus, for [`sample_focused_app`].
#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
enum Focus {
    App,
    Desktop,
    /// A part of Windows that is neither.
    Shell,
}

#[cfg(windows)]
fn focus_of(class: &str, exe: Option<&str>, overlay: bool) -> Focus {
    // An application that stands in for the desktop is a monitor-sized tool window.
    if overlay || matches!(class, "Progman" | "WorkerW" | "SHELLDLL_DefView") {
        return Focus::Desktop;
    }
    let is = |names: &[&str]| exe.is_some_and(|e| names.iter().any(|n| e.eq_ignore_ascii_case(n)));
    // Choosing a wallpaper is a reason to see it move.
    if is(&["frame-rust.exe", "frame-ui.exe"]) {
        return Focus::Desktop;
    }
    if matches!(
        class,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "XamlExplorerHostIslandWindow"
            | "MultitaskingViewFrame"
            | "ForegroundStaging"
            | "#32768"
    ) || is(&[
        "StartMenuExperienceHost.exe",
        "SearchHost.exe",
        "SearchApp.exe",
        "ShellExperienceHost.exe",
        "ShellHost.exe",
        "LockApp.exe",
    ]) {
        return Focus::Shell;
    }
    Focus::App
}

#[cfg(windows)]
fn is_on_screen(hwnd: HWND) -> bool {
    // SAFETY: Read-only queries, which fail for a window that is gone.
    unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() }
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

/// The top-level windows that are the desktop: the shell window, and on Windows 10 the `WorkerW`
/// that carries the icons.
#[cfg(windows)]
fn desktop_windows() -> Vec<isize> {
    // SAFETY: `GetShellWindow` returns the shell's desktop window or null.
    let mut found = vec![unsafe { GetShellWindow() }.0 as isize];
    let mut after = None;
    // SAFETY: Static NUL-terminated class names; a stale handle only ends the walk.
    while let Ok(worker) = unsafe { FindWindowExW(None, after, w!("WorkerW"), None) } {
        // SAFETY: Read-only lookup of a child of the window just found.
        if unsafe { FindWindowExW(Some(worker), None, w!("SHELLDLL_DefView"), None) }.is_ok() {
            found.push(worker.0 as isize);
        }
        after = Some(worker);
    }
    found
}

/// A visible application window that covers the work area of its monitor.
#[cfg(windows)]
struct CoveringWindow {
    monitor: isize,
    hwnd: isize,
    /// It covers the taskbar too, and is not merely maximized over an auto-hidden one.
    fullscreen: bool,
}

/// The maximised and fullscreen windows, topmost first.
#[cfg(windows)]
fn sample_maximized_windows(ignored_hwnds: &HashSet<isize>) -> Vec<CoveringWindow> {
    struct EnumCtx<'a> {
        ignored: &'a HashSet<isize>,
        desktop: Vec<isize>,
        windows: Vec<CoveringWindow>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `EnumCtx` alive for the synchronous `EnumWindows` call.
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx<'_>) };
        if hwnd.0.is_null() || ctx.ignored.contains(&(hwnd.0 as isize)) {
            return BOOL(1);
        }

        // Windows are listed from the front. "Show desktop" brings the desktop forward and
        // leaves a fullscreen window as it was, so what follows the desktop is not seen (#117).
        // SAFETY: Read-only visibility query on the enumerated window.
        if ctx.desktop.contains(&(hwnd.0 as isize)) && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(0);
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
        let (covers_work_area, fullscreen) = if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool()
        {
            let work = PixelRect::from(mi.rcWork);
            let zoomed = unsafe {
                // SAFETY: Read-only Win32 maximized state query on valid top-level `hwnd`.
                IsZoomed(hwnd).as_bool()
            };
            let titled = (style & WS_CAPTION.0) == WS_CAPTION.0;
            (
                work.is_covered_by(rect, if zoomed { 12 } else { 4 }),
                PixelRect::from(mi.rcMonitor).is_covered_by(rect, 2) && !(zoomed && titled),
            )
        } else {
            (false, false)
        };

        if covers_work_area {
            ctx.windows.push(CoveringWindow {
                monitor: hmon.0 as isize,
                hwnd: hwnd.0 as isize,
                fullscreen,
            });
        }
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        ignored: ignored_hwnds,
        desktop: desktop_windows(),
        windows: Vec::new(),
    };
    // SAFETY: `ctx` lives on the stack for the duration of synchronous `EnumWindows`.
    let _ = unsafe { EnumWindows(Some(enum_cb), LPARAM((&raw mut ctx) as isize)) };
    ctx.windows
}

/// Which window made `monitor` count as covered, as "class `X` of app.exe". For the log, so that
/// a wallpaper frozen by some dock or overlay can be traced to it (#155). No window titles.
#[cfg(windows)]
pub(crate) fn describe_covering_window(
    monitor: isize,
    reason: PauseReason,
    ignored_hwnds: &HashSet<isize>,
) -> Option<String> {
    let hwnd = match reason {
        PauseReason::MaximizedWindow => sample_maximized_windows(ignored_hwnds)
            .into_iter()
            .find(|window| window.monitor == monitor)
            .map(|window| HWND(window.hwnd as *mut std::ffi::c_void))?,
        // SAFETY: `GetForegroundWindow` returns the current foreground HWND or null.
        PauseReason::BorderlessFullscreen | PauseReason::AppFocused => unsafe {
            GetForegroundWindow()
        },
        _ => return None,
    };
    if hwnd.0.is_null() {
        return None;
    }
    let mut class = [0u16; 128];
    // SAFETY: `class` is valid writable UTF-16 memory; a stale `hwnd` yields a length of zero.
    let len = unsafe { GetClassNameW(hwnd, &mut class) } as usize;
    let exe = query_hwnd_exe_basename(hwnd).unwrap_or_else(|| "unknown program".to_string());
    Some(format!(
        "class `{}` of {exe}",
        String::from_utf16_lossy(&class[..len])
    ))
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
            energy_saver_active: false,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(0, 0, 1920, 1080))),
            foreground_exe: None,
            maximized_monitors: vec![],
            fullscreen_monitors: vec![],
            app_focused: false,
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
            energy_saver_active: false,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![1],
            fullscreen_monitors: vec![],
            app_focused: false,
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
    fn a_focused_app_or_another_monitor_pauses_when_asked_for() {
        let monitors = [mon("DISPLAY1", 1, PixelRect::new(0, 0, 1920, 1080))];
        let mut signals = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            energy_saver_active: false,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(100, 100, 800, 600))),
            foreground_exe: Some("notepad.exe".to_string()),
            maximized_monitors: vec![],
            fullscreen_monitors: vec![],
            app_focused: true,
        };
        let reason =
            |s: &PauseSignals, p: &PausePolicy| evaluate_pause_states(&monitors, s, p)[0].1;
        let on_focus = PausePolicy {
            pause_on_focus: true,
            ..PausePolicy::default()
        };
        assert_eq!(
            reason(&signals, &PausePolicy::default()),
            PauseReason::Active
        );
        assert_eq!(reason(&signals, &on_focus), PauseReason::AppFocused);
        let exempt = PausePolicy {
            app_rules: vec![AppPauseRule {
                exe_name: "notepad.exe".to_string(),
                behavior: AppRuleBehavior::KeepRunning,
            }],
            ..on_focus.clone()
        };
        assert_eq!(reason(&signals, &exempt), PauseReason::Active);
        signals.app_focused = false;
        assert_eq!(reason(&signals, &on_focus), PauseReason::Active);

        // The worker of monitor 1 hears of windows on monitor 2 as well.
        let together = PausePolicy {
            fullscreen_scope: FullscreenPauseScope::AllMonitors,
            ..PausePolicy::default()
        };
        signals.foreground_window = Some((2, PixelRect::new(1920, 0, 3840, 1080)));
        signals.fullscreen_monitors = vec![2];
        signals.maximized_monitors = vec![2];
        assert_eq!(
            reason(&signals, &PausePolicy::default()),
            PauseReason::Active
        );
        assert_eq!(
            reason(&signals, &together),
            PauseReason::BorderlessFullscreen
        );
        signals.fullscreen_monitors.clear();
        assert_eq!(reason(&signals, &together), PauseReason::MaximizedWindow);
    }

    #[cfg(windows)]
    #[test]
    fn the_shell_is_neither_an_app_nor_the_desktop() {
        assert_eq!(focus_of("Notepad", Some("notepad.exe"), false), Focus::App);
        assert_eq!(
            focus_of("CabinetWClass", Some("explorer.exe"), false),
            Focus::App
        );
        assert_eq!(
            focus_of("Progman", Some("explorer.exe"), false),
            Focus::Desktop
        );
        assert_eq!(
            focus_of("Window Class", Some("frame-rust.exe"), false),
            Focus::Desktop
        );
        assert_eq!(
            focus_of("Shell_TrayWnd", Some("explorer.exe"), false),
            Focus::Shell
        );
        let core = "Windows.UI.Core.CoreWindow";
        assert_eq!(focus_of(core, Some("SearchHost.exe"), false), Focus::Shell);
        assert_eq!(focus_of("Overlay", None, true), Focus::Desktop);
    }

    #[test]
    fn a_window_on_any_monitor_silences_the_wallpaper_when_asked_for() {
        let signals = |maximized: &[isize], fullscreen: &[isize]| PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            energy_saver_active: false,
            has_battery: false,
            on_battery_power: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(0, 0, 1920, 1080))),
            foreground_exe: Some("rgb.exe".to_string()),
            maximized_monitors: maximized.to_vec(),
            fullscreen_monitors: fullscreen.to_vec(),
            app_focused: false,
        };
        let film = signals(&[2], &[2]);
        let maximized = signals(&[2], &[]);
        assert!(!evaluate_window_mute(&film, &PausePolicy::default()));

        let on_fullscreen = PausePolicy {
            mute_on_fullscreen: true,
            ..PausePolicy::default()
        };
        assert!(evaluate_window_mute(&film, &on_fullscreen));
        assert!(!evaluate_window_mute(&maximized, &on_fullscreen));
        assert!(!evaluate_window_mute(&signals(&[], &[]), &on_fullscreen));
        let mut game = signals(&[], &[]);
        game.exclusive_fullscreen = true;
        assert!(evaluate_window_mute(&game, &on_fullscreen));

        let on_maximized = PausePolicy {
            mute_on_maximized: true,
            app_rules: vec![AppPauseRule {
                exe_name: "rgb.exe".to_string(),
                behavior: AppRuleBehavior::KeepRunning,
            }],
            ..PausePolicy::default()
        };
        assert!(evaluate_window_mute(&maximized, &on_maximized));
        // The focused `KeepRunning` application is on monitor 1.
        assert!(!evaluate_window_mute(&signals(&[1], &[]), &on_maximized));
        assert!(evaluate_window_mute(&signals(&[1, 2], &[]), &on_maximized));
    }

    #[test]
    fn energy_saver_pauses_only_when_asked_for_and_not_on_plugged_in_laptop() {
        let monitors = [mon("DISPLAY1", 1, PixelRect::new(0, 0, 1920, 1080))];
        let asked = PausePolicy {
            pause_on_energy_saver: true,
            ..PausePolicy::default()
        };

        // Desktop PC without a battery (`has_battery = false`): pauses with `EnergySaver` only
        // when the user explicitly opted into `pause_on_energy_saver`.
        let desktop = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            energy_saver_active: true,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![],
            fullscreen_monitors: vec![],
            app_focused: false,
        };
        assert!(
            evaluate_pause_states(&monitors, &desktop, &PausePolicy::default())
                .iter()
                .all(|(_, r)| *r == PauseReason::Active)
        );
        assert!(
            evaluate_pause_states(&monitors, &desktop, &asked)
                .iter()
                .all(|(_, r)| *r == PauseReason::EnergySaver)
        );

        // Laptop plugged into AC power (`has_battery = true`, `on_battery_power = false`):
        // Windows 11 26xxx can leave `ENERGY_SAVER_STATUS != 0` set while plugged in, so never
        // freeze playback on AC power (#297).
        let laptop_plugged_in = PauseSignals {
            has_battery: true,
            on_battery_power: false,
            ..desktop.clone()
        };
        assert!(
            evaluate_pause_states(&monitors, &laptop_plugged_in, &asked)
                .iter()
                .all(|(_, r)| *r == PauseReason::Active)
        );

        // Laptop running on battery (`has_battery = true`, `on_battery_power = true`): pauses
        // with distinct `PauseReason::EnergySaver`.
        let laptop_on_battery = PauseSignals {
            has_battery: true,
            on_battery_power: true,
            ..desktop
        };
        assert!(
            evaluate_pause_states(&monitors, &laptop_on_battery, &asked)
                .iter()
                .all(|(_, r)| *r == PauseReason::EnergySaver)
        );
    }

    #[test]
    fn power_flags_decode_battery_presence_and_ac_status() {
        // Laptop plugged in (ACLineStatus=1, BatteryFlag=1 high, SystemStatusFlag=0).
        assert_eq!(power_flags_from_status(0, 1, 1), (false, false, true));
        // Laptop on battery with Battery Saver ON.
        assert_eq!(power_flags_from_status(1, 0, 2), (true, true, true));
        // Desktop PC with no system battery (BatteryFlag=128).
        assert_eq!(power_flags_from_status(0, 1, 128), (false, false, false));
        // Unknown battery status (BatteryFlag=255) falls back to no-battery.
        assert_eq!(power_flags_from_status(0, 1, 255), (false, false, false));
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
            energy_saver_active: false,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![],
            fullscreen_monitors: vec![],
            app_focused: false,
        };
        let states = evaluate_pause_states(&monitors, &battery, &PausePolicy::default());
        assert!(states.iter().all(|(_, r)| *r == PauseReason::BatterySaver));

        let on_batt_signals = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            energy_saver_active: false,
            on_battery_power: true,
            has_battery: true,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![],
            fullscreen_monitors: vec![],
            app_focused: false,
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
            energy_saver_active: false,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: None,
            foreground_exe: None,
            maximized_monitors: vec![],
            fullscreen_monitors: vec![],
            app_focused: false,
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
            energy_saver_active: false,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(100, 100, 800, 600))),
            foreground_exe: Some("obs64.exe".to_string()),
            maximized_monitors: vec![],
            fullscreen_monitors: vec![],
            app_focused: false,
        };
        assert_eq!(
            evaluate_pause_states(&monitors, &obs, &policy)[0].1,
            PauseReason::AppRulePause
        );
        assert!(!evaluate_app_rule_mute(&obs, &policy));

        let chrome_max = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            energy_saver_active: false,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(0, 0, 1920, 1080))),
            foreground_exe: Some("chrome.exe".to_string()),
            maximized_monitors: vec![1],
            fullscreen_monitors: vec![],
            app_focused: false,
        };
        assert_eq!(
            evaluate_pause_states(&monitors, &chrome_max, &policy)[0].1,
            PauseReason::Active
        );

        let vlc = PauseSignals {
            session_locked: false,
            battery_saver_active: false,
            energy_saver_active: false,
            on_battery_power: false,
            has_battery: false,
            exclusive_fullscreen: false,
            foreground_window: Some((1, PixelRect::new(100, 100, 900, 600))),
            foreground_exe: Some("vlc.exe".to_string()),
            maximized_monitors: vec![],
            fullscreen_monitors: vec![],
            app_focused: false,
        };
        assert_eq!(
            evaluate_pause_states(&monitors, &vlc, &policy)[0].1,
            PauseReason::Active
        );
        assert!(evaluate_app_rule_mute(&vlc, &policy));
    }
}
