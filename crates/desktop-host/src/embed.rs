//! Windows 10 and Windows 11 24H2 (`Raised Desktop`) Progman/WorkerW probing
//! and window embedding logic.

use std::fmt;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    InvalidateRect, RDW_ALLCHILDREN, RDW_ERASE, RDW_FRAME, RDW_INVALIDATE, RDW_UPDATENOW,
    RedrawWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GW_HWNDPREV, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
    GetWindow, GetWindowLongPtrW, GetWindowRect, IsWindow, LWA_ALPHA, SMTO_NORMAL, SWP_HIDEWINDOW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageTimeoutW,
    SetLayeredWindowAttributes, SetParent, SetWindowLongPtrW, SetWindowPos, WS_CAPTION, WS_CHILD,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    WS_THICKFRAME,
};
use windows::core::{BOOL, PCWSTR};

pub use crate::SurfaceCompositionHint;
use crate::error::{DesktopHostError, Result, last_win32_err};
use crate::monitor::{PixelRect, map_screen_rect_to_parent};
use crate::raii::to_wide_null;

/// Undocumented Explorer message that transitions the desktop into Raised / WorkerW mode.
const WM_SPAWN_WORKER: u32 = 0x052C;

/// Embedding mode chosen by runtime inspection of Explorer's window hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingMode {
    /// Windows 11 24H2+ Raised Desktop: `Progman` (with `WS_EX_NOREDIRECTIONBITMAP`)
    /// directly hosts `SHELLDLL_DefView` and child `WorkerW`. Our window is parented
    /// to `Progman` and placed immediately behind `SHELLDLL_DefView`.
    RaisedDesktopProgmanChild,
    /// Windows 10 / Windows 11 <=23H2: a sibling top-level `WorkerW` sits behind
    /// the window hosting `SHELLDLL_DefView`. Our window is parented to that `WorkerW`.
    ClassicWorkerWSibling,
    /// Fallback when `Progman` has a child `WorkerW` but `SHELLDLL_DefView` is missing
    /// (e.g., hidden desktop icons on some 24H2 builds).
    ProgmanChildWorkerWFallback,
    /// Not on the desktop: parented to a window supplied by the caller (screen saver).
    HostWindowChild,
}

/// Snapshot of the live Windows desktop window hierarchy for diagnostics and strategy selection.
#[derive(Debug, Clone)]
pub struct DesktopHierarchySnapshot {
    /// `Progman` top-level handle (raw `isize`, 0 if missing).
    pub progman: isize,
    /// `Progman` extended styles (`GWL_EXSTYLE`).
    pub progman_ex_style: u32,
    /// Whether `Progman` has `WS_EX_NOREDIRECTIONBITMAP` (Windows 11 24H2 indicator).
    pub progman_has_no_redirection_bitmap: bool,
    /// Direct child `SHELLDLL_DefView` under `Progman`, if present.
    pub progman_child_defview: Option<isize>,
    /// Direct child `WorkerW` under `Progman`, if present.
    pub progman_child_workerw: Option<isize>,
    /// Top-level window (either `Progman` or `WorkerW`) that directly owns `SHELLDLL_DefView`.
    pub top_level_defview_owner: Option<(isize, String)>,
    /// Classic sibling top-level `WorkerW` immediately behind `top_level_defview_owner`.
    pub classic_sibling_workerw: Option<isize>,
    /// `Progman` window rectangle in virtual screen pixels.
    pub progman_rect: Option<PixelRect>,
}

impl fmt::Display for DesktopHierarchySnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Desktop Hierarchy Snapshot:")?;
        writeln!(
            f,
            "  Progman: 0x{:X} (ex_style=0x{:08X}, WS_EX_NOREDIRECTIONBITMAP={})",
            self.progman, self.progman_ex_style, self.progman_has_no_redirection_bitmap
        )?;
        if let Some(r) = self.progman_rect {
            writeln!(
                f,
                "  Progman rect: ({}, {})..({}, {}) [{}x{}]",
                r.left,
                r.top,
                r.right,
                r.bottom,
                r.width(),
                r.height()
            )?;
        }
        writeln!(
            f,
            "  Progman direct child SHELLDLL_DefView: {:?}",
            self.progman_child_defview.map(|h| format!("0x{h:X}"))
        )?;
        writeln!(
            f,
            "  Progman direct child WorkerW: {:?}",
            self.progman_child_workerw.map(|h| format!("0x{h:X}"))
        )?;
        writeln!(
            f,
            "  Top-level SHELLDLL_DefView owner: {:?}",
            self.top_level_defview_owner
                .as_ref()
                .map(|(h, cls)| format!("0x{h:X} ({cls})"))
        )?;
        writeln!(
            f,
            "  Classic sibling top-level WorkerW: {:?}",
            self.classic_sibling_workerw.map(|h| format!("0x{h:X}"))
        )
    }
}

/// Resolved target where wallpaper windows should be parented and Z-ordered.
#[derive(Debug, Clone)]
pub struct DesktopEmbedTarget {
    /// Selected strategy.
    pub mode: EmbeddingMode,
    /// Parent window handle (`Progman` on 24H2 Raised Desktop, `WorkerW` on classic).
    pub parent_hwnd: HWND,
    /// Optional sibling window to place our wallpaper strictly behind (`SHELLDLL_DefView` on 24H2).
    pub insert_after_hwnd: Option<HWND>,
    /// Diagnostic snapshot captured during probe.
    pub snapshot: DesktopHierarchySnapshot,
}

/// Lists top-level windows matching shell/desktop classes (`Progman`, `WorkerW`,
/// `Shell_TrayWnd`, etc.) along with total top-level window count for diagnostics.
#[must_use]
pub fn list_top_level_shell_windows() -> (usize, Vec<(isize, String)>) {
    struct ListState {
        total: usize,
        matches: Vec<(isize, String)>,
    }

    unsafe extern "system" fn proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` points to `ListState` owned by `list_top_level_shell_windows`.
        let state = unsafe { &mut *(lparam.0 as *mut ListState) };
        state.total += 1;
        let mut buf = [0u16; 128];
        // SAFETY: `buf` is valid writable UTF-16 memory.
        let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        let cls = String::from_utf16_lossy(&buf[..len]);
        if cls == "Progman"
            || cls == "WorkerW"
            || cls == "Shell_TrayWnd"
            || cls.contains("Desktop")
            || cls.contains("Shell")
        {
            state.matches.push((hwnd.0 as isize, cls));
        }
        BOOL(1)
    }

    let mut state = ListState {
        total: 0,
        matches: Vec::new(),
    };
    let ptr = std::ptr::from_mut(&mut state).cast::<()>() as isize;
    // SAFETY: `state` stays alive for the synchronous `EnumWindows` call.
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(ptr));
    }
    (state.total, state.matches)
}

/// Probes the current desktop window hierarchy without mutating Explorer state.
pub fn inspect_desktop_hierarchy() -> Result<DesktopHierarchySnapshot> {
    let progman_cls = to_wide_null("Progman");
    let defview_cls = to_wide_null("SHELLDLL_DefView");
    let workerw_cls = to_wide_null("WorkerW");

    // SAFETY: `progman_cls` is NUL-terminated UTF-16.
    let progman = match unsafe { FindWindowW(PCWSTR::from_raw(progman_cls.as_ptr()), None) } {
        Ok(hwnd) if !hwnd.0.is_null() => hwnd,
        Ok(_) => return Err(DesktopHostError::ProgmanNotFound),
        Err(err) => {
            tracing::debug!(error = %err, "FindWindowW(Progman) returned null/error");
            return Err(DesktopHostError::ProgmanNotFound);
        }
    };

    // SAFETY: `progman` is a valid HWND returned by `FindWindowW`.
    let progman_ex_style = unsafe { GetWindowLongPtrW(progman, GWL_EXSTYLE) } as u32;
    let progman_has_no_redirection_bitmap = (progman_ex_style & WS_EX_NOREDIRECTIONBITMAP.0) != 0;

    let mut rect = RECT::default();
    // SAFETY: `progman` is valid and `rect` is writable.
    let progman_rect = unsafe { GetWindowRect(progman, &mut rect) }
        .ok()
        .map(|()| PixelRect::from(rect));

    // SAFETY: All class strings are NUL-terminated UTF-16 and `progman` is valid.
    let progman_child_defview = unsafe {
        FindWindowExW(
            Some(progman),
            None,
            PCWSTR::from_raw(defview_cls.as_ptr()),
            None,
        )
    }
    .ok()
    .filter(|h| !h.0.is_null())
    .map(|h| h.0 as isize);

    // SAFETY: All class strings are NUL-terminated UTF-16 and `progman` is valid.
    let progman_child_workerw = unsafe {
        FindWindowExW(
            Some(progman),
            None,
            PCWSTR::from_raw(workerw_cls.as_ptr()),
            None,
        )
    }
    .ok()
    .filter(|h| !h.0.is_null())
    .map(|h| h.0 as isize);

    let (top_level_defview_owner, classic_sibling_workerw) = find_top_level_defview_and_workerw();

    Ok(DesktopHierarchySnapshot {
        progman: progman.0 as isize,
        progman_ex_style,
        progman_has_no_redirection_bitmap,
        progman_child_defview,
        progman_child_workerw,
        top_level_defview_owner,
        classic_sibling_workerw,
        progman_rect,
    })
}

/// Sends `0x052C` to `Progman` to ensure the wallpaper layer exists, then selects
/// the best embedding target for the active Windows version (24H2 Raised Desktop or classic).
pub fn probe_and_prepare_desktop() -> Result<DesktopEmbedTarget> {
    let progman_cls = to_wide_null("Progman");
    // SAFETY: `progman_cls` is NUL-terminated UTF-16.
    let progman = unsafe { FindWindowW(PCWSTR::from_raw(progman_cls.as_ptr()), None) }
        .map_err(|_| DesktopHostError::ProgmanNotFound)?;
    if progman.0.is_null() {
        return Err(DesktopHostError::ProgmanNotFound);
    }

    let mut result: usize = 0;
    // SAFETY: Sending `0x052C` (`0xD, 0x1`) to `Progman` with a 1000ms timeout is the standard
    // Explorer trigger to initialize the Raised Desktop / WorkerW wallpaper layer.
    unsafe {
        let _ = SendMessageTimeoutW(
            progman,
            WM_SPAWN_WORKER,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            Some(&mut result),
        );
    }

    let mut snapshot = inspect_desktop_hierarchy()?;

    // If neither 24H2 child WorkerW nor classic sibling WorkerW appeared yet, retry with (0, 0).
    if snapshot.progman_child_workerw.is_none() && snapshot.classic_sibling_workerw.is_none() {
        // SAFETY: Fallback `0x052C` trigger with zero parameters for older Windows builds.
        unsafe {
            let _ = SendMessageTimeoutW(
                progman,
                WM_SPAWN_WORKER,
                WPARAM(0),
                LPARAM(0),
                SMTO_NORMAL,
                1000,
                Some(&mut result),
            );
        }
        snapshot = inspect_desktop_hierarchy()?;
    }

    // Strategy selection:
    // 1. Windows 11 24H2+ Raised Desktop: Progman has WS_EX_NOREDIRECTIONBITMAP or directly
    //    owns BOTH SHELLDLL_DefView and a child WorkerW.
    if let Some(defview_raw) = snapshot.progman_child_defview
        && (snapshot.progman_has_no_redirection_bitmap || snapshot.progman_child_workerw.is_some())
    {
        tracing::info!(
            mode = ?EmbeddingMode::RaisedDesktopProgmanChild,
            progman = format!("0x{:X}", snapshot.progman),
            defview = format!("0x{defview_raw:X}"),
            "selected Windows 11 24H2 Raised Desktop embedding"
        );
        return Ok(DesktopEmbedTarget {
            mode: EmbeddingMode::RaisedDesktopProgmanChild,
            parent_hwnd: progman,
            insert_after_hwnd: Some(HWND(defview_raw as *mut _)),
            snapshot,
        });
    }

    // 2. Classic Windows 10 / Windows 11 <=23H2 sibling top-level WorkerW.
    if let Some(workerw_raw) = snapshot.classic_sibling_workerw {
        return Ok(DesktopEmbedTarget {
            mode: EmbeddingMode::ClassicWorkerWSibling,
            parent_hwnd: HWND(workerw_raw as *mut _),
            insert_after_hwnd: None,
            snapshot,
        });
    }

    // 3. Fallback: Progman owns a child WorkerW even though SHELLDLL_DefView was not found
    //    (e.g., desktop icons hidden on 24H2).
    if let Some(child_workerw_raw) = snapshot.progman_child_workerw {
        return Ok(DesktopEmbedTarget {
            mode: EmbeddingMode::ProgmanChildWorkerWFallback,
            parent_hwnd: HWND(child_workerw_raw as *mut _),
            insert_after_hwnd: None,
            snapshot,
        });
    }

    Err(DesktopHostError::DesktopTargetNotFound)
}

/// Builds a target that parents wallpaper windows into an existing window instead of the desktop.
pub fn host_window_target(parent_hwnd: HWND) -> Result<DesktopEmbedTarget> {
    // SAFETY: `IsWindow` accepts any handle value and only reports whether it is a live window.
    if !unsafe { IsWindow(Some(parent_hwnd)) }.as_bool() {
        return Err(DesktopHostError::InvalidWindowHandle(
            "host window does not exist",
        ));
    }
    Ok(DesktopEmbedTarget {
        mode: EmbeddingMode::HostWindowChild,
        parent_hwnd,
        insert_after_hwnd: None,
        snapshot: DesktopHierarchySnapshot {
            progman: 0,
            progman_ex_style: 0,
            progman_has_no_redirection_bitmap: false,
            progman_child_defview: None,
            progman_child_workerw: None,
            top_level_defview_owner: None,
            classic_sibling_workerw: None,
            progman_rect: None,
        },
    })
}

/// Parents `child_hwnd` into the resolved desktop target, applies appropriate child and
/// composition styles, maps `monitor_screen_rect` into parent client coordinates, and
/// sets Z-order strictly behind desktop icons.
pub fn attach_window_to_desktop(
    child_hwnd: HWND,
    target: &DesktopEmbedTarget,
    monitor_screen_rect: PixelRect,
    composition_hint: SurfaceCompositionHint,
) -> Result<PixelRect> {
    attach_window_to_desktop_with_visibility(
        child_hwnd,
        target,
        monitor_screen_rect,
        composition_hint,
        true,
    )
}

/// Same as [`attach_window_to_desktop`], optionally keeping the newly embedded window hidden
/// (`visible == false`) until frame 1 has been presented so wallpaper switching has zero flash.
pub fn attach_window_to_desktop_with_visibility(
    child_hwnd: HWND,
    target: &DesktopEmbedTarget,
    monitor_screen_rect: PixelRect,
    composition_hint: SurfaceCompositionHint,
    visible: bool,
) -> Result<PixelRect> {
    if child_hwnd.0.is_null() {
        return Err(DesktopHostError::InvalidWindowHandle("child_hwnd is null"));
    }

    // Strip top-level chrome styles and ensure WS_CHILD before/during reparenting.
    // SAFETY: `child_hwnd` is verified non-null and owned by the caller.
    let style = unsafe { GetWindowLongPtrW(child_hwnd, GWL_STYLE) } as u32;
    let new_style = (style & !(WS_POPUP.0 | WS_CAPTION.0 | WS_THICKFRAME.0)) | WS_CHILD.0;
    // SAFETY: Updating standard window style bits on caller-owned `child_hwnd`.
    unsafe {
        let _ = SetWindowLongPtrW(child_hwnd, GWL_STYLE, new_style as isize);
    }

    // Apply extended styles suited for desktop hosting (no taskbar button, no focus stealing).
    // SAFETY: Reading extended styles on caller-owned `child_hwnd`.
    let ex_style = unsafe { GetWindowLongPtrW(child_hwnd, GWL_EXSTYLE) } as u32;
    let mut new_ex_style = ex_style | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;

    if target.mode == EmbeddingMode::RaisedDesktopProgmanChild {
        match composition_hint {
            SurfaceCompositionHint::LayeredChild => {
                new_ex_style = (new_ex_style & !WS_EX_NOREDIRECTIONBITMAP.0) | WS_EX_LAYERED.0;
            }
            SurfaceCompositionHint::DirectCompositionChild => {
                new_ex_style = (new_ex_style & !WS_EX_LAYERED.0) | WS_EX_NOREDIRECTIONBITMAP.0;
            }
        }
    }

    // SAFETY: Updating extended style bits on caller-owned `child_hwnd`.
    unsafe {
        let _ = SetWindowLongPtrW(child_hwnd, GWL_EXSTYLE, new_ex_style as isize);
    }

    if (new_ex_style & WS_EX_LAYERED.0) != 0 {
        // SAFETY: `child_hwnd` has `WS_EX_LAYERED`; setting full opacity (255) makes
        // DWM compose the child window cleanly underneath `SHELLDLL_DefView`.
        unsafe { SetLayeredWindowAttributes(child_hwnd, COLORREF(0), 255, LWA_ALPHA) }
            .map_err(|e| crate::error::win32_err("SetLayeredWindowAttributes", e))?;
    }

    // SAFETY: Parenting `child_hwnd` to Explorer's validated `parent_hwnd` (`Progman` or `WorkerW`).
    let prev_parent = unsafe { SetParent(child_hwnd, Some(target.parent_hwnd)) };
    if prev_parent.is_err() {
        return Err(last_win32_err("SetParent"));
    }

    let local_rect = map_screen_rect_to_parent(target.parent_hwnd, monitor_screen_rect);

    let vis_flag = if visible {
        SWP_SHOWWINDOW
    } else {
        SWP_HIDEWINDOW
    };
    let flags = if target.insert_after_hwnd.is_some() {
        SWP_NOACTIVATE | vis_flag
    } else {
        SWP_NOACTIVATE | SWP_NOZORDER | vis_flag
    };

    // SAFETY: Positioning caller-owned `child_hwnd` inside `target.parent_hwnd` using
    // mapped parent client coordinates and placing it directly behind `SHELLDLL_DefView` if set.
    unsafe {
        SetWindowPos(
            child_hwnd,
            target.insert_after_hwnd,
            local_rect.left,
            local_rect.top,
            local_rect.width() as i32,
            local_rect.height() as i32,
            flags,
        )
    }
    .map_err(|e| crate::error::win32_err("SetWindowPos", e))?;

    Ok(local_rect)
}

/// Reveals a previously hidden embedded wallpaper window directly behind desktop icons without
/// stealing keyboard focus.
pub fn show_embedded_window(child_hwnd: HWND, target: &DesktopEmbedTarget) {
    if child_hwnd.0.is_null() {
        return;
    }
    let flags = if target.insert_after_hwnd.is_some() {
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW
    } else {
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW
    };
    // SAFETY: `child_hwnd` is caller-owned and non-null; `SWP_NOACTIVATE | SWP_SHOWWINDOW`
    // reveals it cleanly behind `SHELLDLL_DefView` without disturbing foreground focus.
    unsafe {
        let _ = SetWindowPos(child_hwnd, target.insert_after_hwnd, 0, 0, 0, 0, flags);
    }
}

/// Re-pins an embedded wallpaper window strictly behind `SHELLDLL_DefView` if a child surface
/// (such as `libmpv` D3D11 flip or WebView2) or Explorer desktop click floated it to the top of
/// `Progman`'s Z-order.
pub fn ensure_window_behind_icons(child_hwnd: HWND, target: &DesktopEmbedTarget) {
    if child_hwnd.0.is_null() {
        return;
    }
    let Some(defview) = target.insert_after_hwnd else {
        return;
    };
    // SAFETY: `child_hwnd` is caller-owned and non-null; `GW_HWNDPREV` inspects the sibling
    // immediately in front of it without mutating state.
    let prev = unsafe { GetWindow(child_hwnd, GW_HWNDPREV) }
        .ok()
        .filter(|h| !h.0.is_null());
    if prev.is_none() {
        tracing::debug!("wallpaper window floated above SHELLDLL_DefView; restoring Z-order");
        // SAFETY: Re-pins `child_hwnd` behind `defview` without moving, resizing, or activating.
        unsafe {
            let _ = SetWindowPos(
                child_hwnd,
                Some(defview),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

/// Triggers a non-destructive repaint of the desktop host window after removing
/// our wallpaper windows so no frozen frame remains visible.
pub fn refresh_desktop_surface(parent_hwnd: HWND) {
    if parent_hwnd.0.is_null() {
        return;
    }
    // SAFETY: `InvalidateRect` and `RedrawWindow` are non-destructive repaint requests
    // and never modify system settings or registry keys.
    unsafe {
        let _ = InvalidateRect(Some(parent_hwnd), None, true);
        let _ = RedrawWindow(
            Some(parent_hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
    }
}

struct EnumSearchState {
    defview_cls: Vec<u16>,
    workerw_cls: Vec<u16>,
    owner: Option<(isize, String)>,
    sibling_workerw: Option<isize>,
}

fn find_top_level_defview_and_workerw() -> (Option<(isize, String)>, Option<isize>) {
    let mut state = EnumSearchState {
        defview_cls: to_wide_null("SHELLDLL_DefView"),
        workerw_cls: to_wide_null("WorkerW"),
        owner: None,
        sibling_workerw: None,
    };
    let ptr = std::ptr::from_mut(&mut state).cast::<()>() as isize;

    // SAFETY: `state` remains valid for the entire synchronous `EnumWindows` call.
    unsafe {
        let _ = EnumWindows(Some(enum_top_level_proc), LPARAM(ptr));
    }

    (state.owner, state.sibling_workerw)
}

unsafe extern "system" fn enum_top_level_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` carries the `*mut EnumSearchState` owned by `find_top_level_defview_and_workerw`.
    let state = unsafe { &mut *(lparam.0 as *mut EnumSearchState) };

    // SAFETY: `defview_cls` is NUL-terminated UTF-16 and `hwnd` is an enumerated top-level HWND.
    let defview = unsafe {
        FindWindowExW(
            Some(hwnd),
            None,
            PCWSTR::from_raw(state.defview_cls.as_ptr()),
            None,
        )
    };
    if let Ok(dv) = defview
        && !dv.0.is_null()
    {
        let mut buf = [0u16; 128];
        // SAFETY: `buf` is valid writable UTF-16 memory.
        let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        let cls = String::from_utf16_lossy(&buf[..len]);
        state.owner = Some((hwnd.0 as isize, cls));

        // Look for the classic top-level sibling WorkerW immediately after `hwnd`.
        // SAFETY: `workerw_cls` is NUL-terminated UTF-16.
        if let Ok(w) = unsafe {
            FindWindowExW(
                None,
                Some(hwnd),
                PCWSTR::from_raw(state.workerw_cls.as_ptr()),
                None,
            )
        } && !w.0.is_null()
        {
            state.sibling_workerw = Some(w.0 as isize);
        }
        return BOOL(0);
    }

    BOOL(1)
}
