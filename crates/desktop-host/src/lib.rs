//! Windows desktop wallpaper window hosting (Progman/WorkerW embedding,
//! multi-monitor lifecycle, DPI handling, fullscreen/battery pause, and input forwarding).

#[cfg(windows)]
pub mod app_embed;
#[cfg(windows)]
pub mod desktop_picture;
#[cfg(windows)]
pub mod embed;
#[cfg_attr(
    all(not(windows), not(target_os = "linux")),
    path = "error_unsupported.rs"
)]
pub mod error;
#[cfg_attr(
    all(not(windows), not(target_os = "linux")),
    path = "host_unsupported.rs"
)]
#[cfg(not(target_os = "linux"))]
pub mod host;
#[cfg(windows)]
pub mod icons;
#[cfg(any(windows, target_os = "linux"))]
pub mod input;
#[cfg(any(windows, target_os = "linux"))]
pub mod monitor;
#[cfg(any(windows, target_os = "linux"))]
pub mod pause;
#[cfg(windows)]
pub mod raii;
#[cfg(windows)]
pub mod system;
#[cfg(windows)]
pub mod transition;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod window;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(windows)]
pub use app_embed::{EmbeddedAppWallpaper, KillOnCloseJob, reparent_window_into_host};
#[cfg(windows)]
pub use embed::{
    DesktopEmbedTarget, DesktopHierarchySnapshot, EmbeddingMode, attach_window_to_desktop,
    inspect_desktop_hierarchy, list_top_level_shell_windows, probe_and_prepare_desktop,
    refresh_desktop_surface,
};
pub use error::{DesktopHostError, Result};
#[cfg(windows)]
pub use host::DesktopHost;
#[cfg(all(not(windows), not(target_os = "linux")))]
pub use host::{DesktopHost, DesktopHostConfig};
#[cfg(any(windows, target_os = "linux"))]
pub use input::{CursorSnapshot, project_cursor_to_monitors};
#[cfg(windows)]
pub use input::{
    ctrl_is_down, poll_left_mouse_button, register_raw_mouse_input, sample_cursor_snapshot,
};
#[cfg(any(windows, target_os = "linux"))]
pub use monitor::{DEFAULT_DPI, MonitorInfo, MonitorTopologyDiff, PixelRect};
#[cfg(windows)]
pub use monitor::{
    enable_per_monitor_dpi_awareness, enumerate_monitors, map_screen_rect_to_parent,
};
#[cfg(any(windows, target_os = "linux"))]
pub use pause::{
    AppPauseRule, AppRuleBehavior, FullscreenPauseScope, PausePolicy, PauseReason, PauseSignals,
    evaluate_app_rule_mute, evaluate_pause_states, evaluate_window_mute,
};
#[cfg(windows)]
pub use pause::{
    query_battery_saver_active, query_on_battery_power, sample_focused_app,
    sample_live_pause_signals,
};
#[cfg(windows)]
pub use tray::SystemTrayIcon;
#[cfg(windows)]
pub use window::{Synthetic24h2Host, WallpaperWindow};

#[cfg(target_os = "linux")]
pub use linux::{
    DesktopEmbedTarget, DesktopHierarchySnapshot, DesktopHost, EmbeddedAppWallpaper, EmbeddingMode,
    NamedEvent, NativeWindowHandle, Synthetic24h2Host, SystemTrayIcon, WallpaperWindow,
    compositor_connection_lost, enable_per_monitor_dpi_awareness, enumerate_monitors,
    inspect_desktop_hierarchy, list_top_level_shell_windows, lower_process_priority_below_normal,
    lower_process_tree_priority_below_normal, poll_left_mouse_button, probe_and_prepare_desktop,
    refresh_desktop_surface, set_tray_wake_handler, signal_named_event, take_tray_activation_token,
    trim_process_tree_working_sets, trim_process_working_set, trim_webview_children_working_sets,
};

#[cfg(any(windows, target_os = "linux"))]
use std::collections::HashMap;
#[cfg(any(windows, target_os = "linux"))]
use std::path::{Path, PathBuf};
#[cfg(any(windows, target_os = "linux"))]
use std::sync::Arc;
#[cfg(any(windows, target_os = "linux"))]
use std::time::Duration;

#[cfg(any(windows, target_os = "linux"))]
/// High-level events produced by [`DesktopHost::poll_events`].
#[derive(Debug, Default)]
pub struct HostFrameEvents {
    /// Monitor topology diff (if displays were added, resized, DPI-changed, or removed).
    pub topology_diff: MonitorTopologyDiff,
    /// `true` if `explorer.exe` restarted and all wallpaper windows were re-embedded.
    pub explorer_reattached: bool,
    /// Latest cursor snapshot if the cursor moved or changed monitor.
    pub cursor: Option<CursorSnapshot>,
    /// Current per-monitor pause reasons keyed by monitor device name.
    pub pause_states: Arc<HashMap<String, PauseReason>>,
    /// `true` if a user-defined per-app rule requests muting audio while the current foreground
    /// application is active.
    pub app_rule_mute: bool,
    /// `true` while a fullscreen or maximized window on any monitor silences the wallpaper.
    pub window_mute: bool,
    /// `true` if `WM_QUIT` was received.
    pub quit_requested: bool,
}

#[cfg(any(windows, target_os = "linux"))]
impl HostFrameEvents {
    /// Returns `true` if every monitor in `pause_states` is currently paused.
    #[must_use]
    pub fn all_monitors_paused(&self) -> bool {
        !self.pause_states.is_empty() && self.pause_states.values().all(|r| r.is_paused())
    }
}

#[cfg(any(windows, target_os = "linux"))]
/// Configuration for [`DesktopHost`].
#[derive(Debug, Clone)]
pub struct DesktopHostConfig {
    /// Composition style applied to child wallpaper windows on Windows 11 24H2.
    pub composition_hint: SurfaceCompositionHint,
    /// Fullscreen / battery saver / lock-screen pause policy.
    pub pause_policy: PausePolicy,
    /// Enable primary-button input (background Raw Input on Windows, exposed layer-shell surfaces on Linux).
    pub enable_raw_mouse_input: bool,
    /// Use a synthetic 24H2 host window instead of live Explorer `Progman` (for tests/sandboxes).
    pub synthetic_host: bool,
    /// Optional Windows display device name (e.g. `\\.\DISPLAY1`) to bind only one monitor
    /// when running independent per-monitor wallpaper workers.
    pub target_monitor: Option<String>,
    /// Keep newly created embedded windows hidden until [`DesktopHost::reveal_windows`] is called
    /// after frame 1 presents, eliminating empty desktop flashes during wallpaper transitions.
    pub start_hidden: bool,
    /// Stretch a single virtual-desktop-spanning wallpaper window across all connected displays.
    pub span_all_monitors: bool,
}

#[cfg(any(windows, target_os = "linux"))]
impl Default for DesktopHostConfig {
    fn default() -> Self {
        Self {
            composition_hint: SurfaceCompositionHint::DirectCompositionChild,
            pause_policy: PausePolicy::default(),
            enable_raw_mouse_input: cfg!(windows),
            synthetic_host: false,
            target_monitor: None,
            start_hidden: false,
            span_all_monitors: false,
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
/// Presentation surface hint controlling extended styles when embedding a child HWND.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceCompositionHint {
    /// Classic GDI or `DxgiFromHwnd` swapchain; adds `WS_EX_LAYERED` + opaque alpha on 24H2.
    LayeredChild,
    /// DirectComposition (`wgpu` `DxgiFromVisual` / `CreateSwapChainForComposition`);
    /// uses `WS_EX_NOREDIRECTIONBITMAP` (or `WS_EX_LAYERED` fallback if requested).
    DirectCompositionChild,
}

#[cfg(any(windows, target_os = "linux"))]
/// User action triggered from the Windows system tray icon menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    /// User clicked "Open frame-rust" or double-clicked the tray icon in UI mode.
    OpenUi,
    /// User clicked "Next Wallpaper" in UI mode.
    NextWallpaper,
    /// User clicked "Next Playlist" (offered once a playlist has wallpapers).
    NextPlaylist,
    /// User clicked "Pause Wallpaper" / "Resume Wallpaper".
    TogglePause,
    /// User clicked "Mute Audio" / "Unmute Audio".
    ToggleMute,
    /// User clicked "Reload Wallpaper".
    Reload,
    /// User clicked "Exit frame-rust".
    Exit,
}

#[cfg(any(windows, target_os = "linux"))]
/// Live Win32 verification state of an embedded `WallpaperWindow`.
#[derive(Debug, Clone)]
pub struct EmbeddedWindowInspection {
    /// Window handle.
    pub hwnd: isize,
    /// Reported parent HWND (`Progman` or `WorkerW`).
    pub parent: Option<isize>,
    /// Sibling window immediately in front in Z-order (expected: `SHELLDLL_DefView` on 24H2).
    pub prev_in_z_order: Option<isize>,
    /// Actual screen bounds reported by `GetWindowRect`.
    pub screen_rect: Option<PixelRect>,
}

#[cfg(any(windows, target_os = "linux"))]
/// Configuration for launching and embedding an Application wallpaper executable.
#[derive(Debug, Clone)]
pub struct AppWallpaperConfig {
    /// Path to the executable (`.exe`).
    pub executable: PathBuf,
    /// Optional working directory (defaults to executable's parent directory).
    pub working_dir: Option<PathBuf>,
    /// Optional command-line arguments passed to the application.
    pub args: Vec<String>,
    /// Maximum time to wait for the child process to create a visible top-level window.
    pub window_discover_timeout: Duration,
}

#[cfg(any(windows, target_os = "linux"))]
impl AppWallpaperConfig {
    /// Creates a config targeting `executable` with a 5-second window discovery timeout.
    #[must_use]
    pub fn new(executable: PathBuf) -> Self {
        Self {
            working_dir: executable.parent().map(Path::to_path_buf),
            executable,
            args: Vec::new(),
            window_discover_timeout: Duration::from_secs(5),
        }
    }
}

/// Hints Windows to trim unused load-time heap pages from this process's working set
/// (via `SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0)`).
///
/// Safe to call once after heavy one-time scene loading (`.pkg` parsing, image decoding,
/// shader compilation) has dropped its temporary buffers.
#[cfg(windows)]
pub fn trim_process_working_set() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle valid for the calling process,
    // and passing `usize::MAX` for both min and max sizes is the documented Win32 signal
    // asking the OS memory manager to trim unused load-time pages from the working set.
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Drops the calling worker process to `BELOW_NORMAL_PRIORITY_CLASS` once initial heavy
/// asset/shader loading has finished, so steady-state wallpaper rendering yields gracefully
/// to foreground games and `frame-ui` while initial switches still run at full CPU speed.
#[cfg(windows)]
pub fn lower_process_priority_below_normal() {
    use windows::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass,
    };
    // SAFETY: `GetCurrentProcess()` returns a valid pseudo-handle for the current process.
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    }
}

#[cfg(windows)]
fn collect_descendant_pids(root_pid: u32) -> Vec<u32> {
    use std::mem::size_of;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    // SAFETY: `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)` takes a read-only process snapshot.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    if snap.is_invalid() {
        return Vec::new();
    }

    let mut edges: Vec<(u32, u32)> = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `snap` is a valid snapshot handle and `entry.dwSize` matches `PROCESSENTRY32W`.
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            edges.push((entry.th32ParentProcessID, entry.th32ProcessID));
            // SAFETY: Continuing iteration over the same valid snapshot handle.
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    // SAFETY: Closing the snapshot handle acquired above.
    unsafe {
        let _ = CloseHandle(snap);
    }

    let mut descendants = Vec::new();
    let mut frontier = vec![root_pid];
    while let Some(parent) = frontier.pop() {
        for &(ppid, pid) in &edges {
            if ppid == parent && pid != root_pid && !descendants.contains(&pid) {
                descendants.push(pid);
                frontier.push(pid);
            }
        }
    }
    descendants
}

/// Trims unused working-set pages for the calling process **and** all descendant child processes
/// (such as WebView2's `msedgewebview2.exe` browser, renderer, and GPU sub-processes).
#[cfg(windows)]
pub fn trim_process_tree_working_sets() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_SET_QUOTA, SetProcessWorkingSetSize,
    };

    trim_process_working_set();
    // SAFETY: `GetCurrentProcessId()` is a pure read-only Win32 query.
    let self_pid = unsafe { GetCurrentProcessId() };
    for pid in collect_descendant_pids(self_pid) {
        // SAFETY: Requesting only `PROCESS_SET_QUOTA` for our own descendant process.
        if let Ok(handle) = unsafe { OpenProcess(PROCESS_SET_QUOTA, false, pid) }
            && !handle.is_invalid()
        {
            // SAFETY: `usize::MAX` min/max requests Windows to trim idle working-set pages.
            unsafe {
                let _ = SetProcessWorkingSetSize(handle, usize::MAX, usize::MAX);
                let _ = CloseHandle(handle);
            }
        }
    }
}

/// Trims unused working-set pages for the calling process and any direct `msedgewebview2.exe`
/// child sub-tree (without touching sibling non-WebView2 children such as `frame-tools.exe`).
#[cfg(windows)]
pub fn trim_webview_children_working_sets() {
    use std::mem::size_of;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_SET_QUOTA, SetProcessWorkingSetSize,
    };

    trim_process_working_set();
    // SAFETY: `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)` takes a read-only process snapshot.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return;
    };
    if snap.is_invalid() {
        return;
    }

    let mut rows: Vec<(u32, u32, String)> = Vec::new();
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: `snap` is valid and `entry.dwSize` matches `PROCESSENTRY32W`.
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
            rows.push((entry.th32ParentProcessID, entry.th32ProcessID, name));
            // SAFETY: Continuing iteration over the same valid snapshot handle.
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    // SAFETY: Closing the snapshot handle acquired above.
    unsafe {
        let _ = CloseHandle(snap);
    }

    // SAFETY: `GetCurrentProcessId()` is a pure read-only Win32 query.
    let self_pid = unsafe { GetCurrentProcessId() };
    let mut frontier: Vec<u32> = rows
        .iter()
        .filter(|(ppid, pid, name)| {
            *ppid == self_pid && *pid != self_pid && name == "msedgewebview2.exe"
        })
        .map(|(_, pid, _)| *pid)
        .collect();
    let mut targets = frontier.clone();
    while let Some(parent) = frontier.pop() {
        for (ppid, pid, _) in &rows {
            if *ppid == parent && *pid != self_pid && !targets.contains(pid) {
                targets.push(*pid);
                frontier.push(*pid);
            }
        }
    }

    for pid in targets {
        // SAFETY: Requesting only `PROCESS_SET_QUOTA` for our own WebView2 sub-process.
        if let Ok(handle) = unsafe { OpenProcess(PROCESS_SET_QUOTA, false, pid) }
            && !handle.is_invalid()
        {
            // SAFETY: `usize::MAX` min/max requests Windows to trim idle working-set pages.
            unsafe {
                let _ = SetProcessWorkingSetSize(handle, usize::MAX, usize::MAX);
                let _ = CloseHandle(handle);
            }
        }
    }
}

/// Drops the calling process and all descendant child processes (e.g. `msedgewebview2.exe`)
/// to `BELOW_NORMAL_PRIORITY_CLASS` so background web wallpapers yield CPU to foreground apps.
#[cfg(windows)]
pub fn lower_process_tree_priority_below_normal() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcessId, OpenProcess, PROCESS_SET_INFORMATION,
        SetPriorityClass,
    };

    lower_process_priority_below_normal();
    // SAFETY: `GetCurrentProcessId()` is a pure read-only Win32 query.
    let self_pid = unsafe { GetCurrentProcessId() };
    for pid in collect_descendant_pids(self_pid) {
        // SAFETY: Requesting only `PROCESS_SET_INFORMATION` for our own descendant process.
        if let Ok(handle) = unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, pid) }
            && !handle.is_invalid()
        {
            // SAFETY: Lowering priority class of a descendant process owned by this session.
            unsafe {
                let _ = SetPriorityClass(handle, BELOW_NORMAL_PRIORITY_CLASS);
                let _ = CloseHandle(handle);
            }
        }
    }
}

/// The event through which the manager asks the worker `pid` to play its video again (#94).
#[cfg(windows)]
#[must_use]
pub fn replay_event_name(pid: u32) -> String {
    format!(r"Local\frame-rust-replay-{pid}")
}

/// A named event this process waits on; each signal is seen once.
#[cfg(windows)]
pub struct NamedSignal(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl NamedSignal {
    /// Creates the event, or opens it if it is already there.
    #[must_use]
    pub fn create(name: &str) -> Option<Self> {
        use windows::Win32::System::Threading::CreateEventW;
        use windows::core::PCWSTR;

        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated UTF-16 valid across the call; the handle is owned.
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::from_raw(wide.as_ptr())) };
        handle.ok().map(Self)
    }

    /// Whether it was signalled since the last call.
    #[must_use]
    pub fn take(&self) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;

        // SAFETY: the handle is open until `Drop`.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

#[cfg(windows)]
impl Drop for NamedSignal {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateEventW` and is closed only here.
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Signals an existing named Win32 event (used by background wallpaper workers to notify
/// `WallpaperSupervisor` that frame 1 has presented so any retiring worker can exit with
/// zero blank-desktop gap).
#[cfg(windows)]
pub fn signal_named_event(name: &str) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
    use windows::core::PCWSTR;

    if name.is_empty() {
        return;
    }
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated UTF-16 valid across the `OpenEventW` call; if a valid
    // handle is returned we signal it and close it immediately before returning.
    unsafe {
        if let Ok(handle) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR::from_raw(wide.as_ptr())) {
            let _ = SetEvent(handle);
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
/// User-visible native tray menu labels. English defaults match the historical menu text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayLabels {
    /// Primary menu item reopening the UI window.
    pub open_ui: String,
    /// Pause toggle label when playback is running.
    pub pause: String,
    /// Pause toggle label when playback is paused.
    pub resume: String,
    /// Mute toggle label when audio is unmuted.
    pub mute: String,
    /// Mute toggle label when audio is muted.
    pub unmute: String,
    /// Advance to the next playlist/library wallpaper.
    pub next_wallpaper: String,
    /// Switch the rotation to the next playlist.
    pub next_playlist: String,
    /// Reload the active wallpaper.
    pub reload: String,
    /// Exit the application.
    pub exit: String,
}

#[cfg(any(windows, target_os = "linux"))]
impl Default for TrayLabels {
    fn default() -> Self {
        Self {
            open_ui: "Open frame-rust".to_string(),
            pause: "Pause".to_string(),
            resume: "Resume".to_string(),
            mute: "Mute".to_string(),
            unmute: "Unmute".to_string(),
            next_wallpaper: "Next Wallpaper".to_string(),
            next_playlist: "Next Playlist".to_string(),
            reload: "Reload".to_string(),
            exit: "Exit".to_string(),
        }
    }
}

/// Returns the crate identifier for smoke testing the workspace layout.
#[must_use]
pub const fn crate_name() -> &'static str {
    "frame-desktop-host"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_smoke_test() {
        assert_eq!(crate_name(), "frame-desktop-host");
    }
}
