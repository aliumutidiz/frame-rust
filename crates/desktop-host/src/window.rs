//! Per-monitor Win32 wallpaper window backed by `OwnedHwnd` and `raw-window-handle`.

use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicUsize, Ordering};

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, Win32WindowHandle, WindowHandle, WindowsDisplayHandle,
};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, FillRect, GetDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, GA_PARENT, GW_HWNDPREV, GetAncestor,
    GetClientRect, GetParent, GetWindow, GetWindowRect, HTTRANSPARENT, IsWindow,
    MA_NOACTIVATEANDEAT, RegisterClassW, SWP_NOACTIVATE, WINDOWPOS, WM_MOUSEACTIVATE, WM_NCHITTEST,
    WM_WINDOWPOSCHANGING, WNDCLASSW, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
    WS_VISIBLE,
};
use windows::core::PCWSTR;

pub use crate::EmbeddedWindowInspection;
use crate::embed::{
    DesktopEmbedTarget, EmbeddingMode, SurfaceCompositionHint, attach_window_to_desktop,
    attach_window_to_desktop_with_visibility, realign_embedded_window, show_embedded_window,
};
use crate::error::{DesktopHostError, Result, last_win32_err, win32_err};
use crate::monitor::{MonitorInfo, PixelRect};
use crate::raii::{
    OwnedBrush, OwnedHwnd, OwnedWindowDc, WindowClassGuard, WindowThread, to_wide_null,
};

static CLASS_COUNTER: AtomicUsize = AtomicUsize::new(1);

/// A single per-monitor wallpaper window embedded behind Windows desktop icons.
#[derive(Debug)]
pub struct WallpaperWindow {
    hwnd: WindowThread,
    _class_guard: WindowClassGuard,
    hinstance: HINSTANCE,
    monitor: MonitorInfo,
    local_rect: PixelRect,
    composition_hint: SurfaceCompositionHint,
}

impl WallpaperWindow {
    /// Creates and embeds a borderless wallpaper window covering `monitor` inside `target`.
    pub fn create_embedded(
        monitor: MonitorInfo,
        target: &DesktopEmbedTarget,
        composition_hint: SurfaceCompositionHint,
    ) -> Result<Self> {
        Self::create_embedded_with_visibility(monitor, target, composition_hint, true)
    }

    /// Creates and embeds a borderless wallpaper window, optionally starting hidden until frame 1
    /// is presented via [`Self::show`] for zero-flash hotswaps.
    pub fn create_embedded_with_visibility(
        monitor: MonitorInfo,
        target: &DesktopEmbedTarget,
        composition_hint: SurfaceCompositionHint,
        visible: bool,
    ) -> Result<Self> {
        // SAFETY: Passing `None` retrieves the `HMODULE` of the current executable.
        let hmodule =
            unsafe { GetModuleHandleW(None) }.map_err(|e| win32_err("GetModuleHandleW", e))?;
        let hinstance = HINSTANCE(hmodule.0);

        let id = CLASS_COUNTER.fetch_add(1, Ordering::Relaxed);
        let class_name = format!("FrameRustWallpaperWindow_{id}");
        let class_name_wide = to_wide_null(&class_name);

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wallpaper_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR::from_raw(class_name_wide.as_ptr()),
            ..Default::default()
        };

        // SAFETY: `wc` points to a valid NUL-terminated class name and `wallpaper_wnd_proc`.
        let atom = unsafe { RegisterClassW(&wc) };
        if atom == 0 {
            return Err(last_win32_err("RegisterClassW"));
        }

        // SAFETY: `class_name_wide` was just registered against `hinstance`.
        let class_guard = unsafe { WindowClassGuard::new(class_name_wide, hinstance) };

        let mut ex_style = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT;
        if target.mode == EmbeddingMode::RaisedDesktopProgmanChild {
            match composition_hint {
                SurfaceCompositionHint::LayeredChild => ex_style |= WS_EX_LAYERED,
                SurfaceCompositionHint::DirectCompositionChild => {
                    ex_style |= WS_EX_NOREDIRECTIONBITMAP;
                }
            }
        }

        let mut base_style = WS_POPUP | WS_CLIPCHILDREN | WS_CLIPSIBLINGS;
        if visible {
            base_style |= WS_VISIBLE;
        }

        let title_wide = to_wide_null(&format!("frame-rust ({})", monitor.device_name));
        let class_name_wide = to_wide_null(&class_name);
        let bounds = monitor.bounds;
        let hwnd = WindowThread::spawn(move || {
            // SAFETY: Passing `None` retrieves the `HMODULE` of the current executable.
            let hmodule =
                unsafe { GetModuleHandleW(None) }.map_err(|e| win32_err("GetModuleHandleW", e))?;
            // SAFETY: `class_name_wide` and `title_wide` are valid NUL-terminated UTF-16, and the
            // class stays registered for longer than the window.
            let raw_hwnd = unsafe {
                CreateWindowExW(
                    ex_style,
                    PCWSTR::from_raw(class_name_wide.as_ptr()),
                    PCWSTR::from_raw(title_wide.as_ptr()),
                    base_style,
                    bounds.left,
                    bounds.top,
                    bounds.width() as i32,
                    bounds.height() as i32,
                    None,
                    None,
                    Some(HINSTANCE(hmodule.0)),
                    None,
                )
            }
            .map_err(|e| win32_err("CreateWindowExW", e))?;

            if raw_hwnd.0.is_null() {
                return Err(DesktopHostError::InvalidWindowHandle(
                    "CreateWindowExW returned null",
                ));
            }

            // SAFETY: `raw_hwnd` was freshly created on this thread and is exclusively owned here.
            Ok(unsafe { OwnedHwnd::from_raw(raw_hwnd) })
        })?;
        let local_rect = attach_window_to_desktop_with_visibility(
            hwnd.raw(),
            target,
            monitor.bounds,
            composition_hint,
            visible,
        )?;

        Ok(Self {
            hwnd,
            _class_guard: class_guard,
            hinstance,
            monitor,
            local_rect,
            composition_hint,
        })
    }

    /// Reveals this embedded wallpaper window behind desktop icons without stealing focus.
    pub fn show(&self, target: &DesktopEmbedTarget) {
        show_embedded_window(self.hwnd.raw(), target);
    }

    /// Returns the raw Win32 `HWND`.
    #[must_use]
    pub const fn hwnd(&self) -> HWND {
        self.hwnd.raw()
    }

    /// Returns the raw Win32 `HWND` as `isize`.
    #[must_use]
    pub fn hwnd_isize(&self) -> isize {
        self.hwnd.as_isize()
    }

    /// Returns the monitor metadata associated with this window.
    #[must_use]
    pub const fn monitor(&self) -> &MonitorInfo {
        &self.monitor
    }

    /// Returns the window's bounds in parent client coordinates.
    #[must_use]
    pub const fn local_rect(&self) -> PixelRect {
        self.local_rect
    }

    /// Returns the surface composition hint used for this window.
    #[must_use]
    pub const fn composition_hint(&self) -> SurfaceCompositionHint {
        self.composition_hint
    }

    /// Whether the window is still there. Windows destroys it with the desktop it is embedded in,
    /// so it does not outlive the `explorer.exe` that owned that desktop.
    #[must_use]
    pub fn exists(&self) -> bool {
        // SAFETY: `IsWindow` accepts any value, also the handle of a destroyed window.
        unsafe { IsWindow(Some(self.hwnd.raw())) }.as_bool()
    }

    /// Re-attaches and repositions this window (e.g. after monitor move/resize or Explorer restart).
    pub fn reattach(&mut self, monitor: MonitorInfo, target: &DesktopEmbedTarget) -> Result<()> {
        let local_rect = attach_window_to_desktop(
            self.hwnd.raw(),
            target,
            monitor.bounds,
            self.composition_hint,
        )?;
        self.monitor = monitor;
        self.local_rect = local_rect;
        Ok(())
    }

    /// Moves this window back over its monitor if the embedding parent moved underneath it.
    /// Returns `true` if the window had to move.
    pub fn realign(&mut self, target: &DesktopEmbedTarget) -> Result<bool> {
        let moved = realign_embedded_window(
            self.hwnd.raw(),
            target,
            self.monitor.bounds,
            self.local_rect,
        )?;
        if let Some(local_rect) = moved {
            self.local_rect = local_rect;
        }
        Ok(moved.is_some())
    }

    /// Paints a solid RGB color directly via GDI (`FillRect`) for Phase 1 Stage 1
    /// non-GPU embedding verification.
    pub fn fill_solid_gdi(&self, r: u8, g: u8, b: u8) -> Result<()> {
        // SAFETY: `self.hwnd.raw()` is a valid owned window.
        let raw_dc = unsafe { GetDC(Some(self.hwnd.raw())) };
        if raw_dc.0.is_null() {
            return Err(last_win32_err("GetDC"));
        }
        // SAFETY: `raw_dc` was acquired via `GetDC` for `self.hwnd.raw()`.
        let dc = unsafe { OwnedWindowDc::from_raw(self.hwnd.raw(), raw_dc) };

        let colorref = COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16));
        // SAFETY: `CreateSolidBrush` creates an owned GDI brush handle.
        let raw_brush = unsafe { CreateSolidBrush(colorref) };
        if raw_brush.0.is_null() {
            return Err(last_win32_err("CreateSolidBrush"));
        }
        // SAFETY: `raw_brush` is a newly created, non-stock brush handle.
        let brush = unsafe { OwnedBrush::from_raw(raw_brush) };

        let mut client = RECT::default();
        // SAFETY: `self.hwnd.raw()` is valid and `client` is writable.
        unsafe { GetClientRect(self.hwnd.raw(), &mut client) }
            .map_err(|e| win32_err("GetClientRect", e))?;

        // SAFETY: `dc`, `client`, and `brush` are all valid for the duration of `FillRect`.
        let filled = unsafe { FillRect(dc.raw(), &client, brush.raw()) };
        if filled == 0 {
            return Err(last_win32_err("FillRect"));
        }

        Ok(())
    }

    /// Queries live Win32 verification metadata (actual parent, previous Z-order sibling,
    /// actual screen bounds) to validate embedding empirically.
    #[must_use]
    pub fn inspect_live_state(&self) -> EmbeddedWindowInspection {
        // SAFETY: `self.hwnd.raw()` is a valid owned window.
        let parent = unsafe { GetParent(self.hwnd.raw()) }
            .ok()
            .filter(|h| !h.0.is_null())
            .or_else(|| {
                // SAFETY: `GetAncestor(GA_PARENT)` is safe on valid owned HWND.
                let a = unsafe { GetAncestor(self.hwnd.raw(), GA_PARENT) };
                (!a.0.is_null()).then_some(a)
            })
            .map(|h| h.0 as isize);

        // SAFETY: `GW_HWNDPREV` returns the window immediately above this window in Z-order.
        let prev_in_z_order = unsafe { GetWindow(self.hwnd.raw(), GW_HWNDPREV) }
            .ok()
            .filter(|h| !h.0.is_null())
            .map(|h| h.0 as isize);

        let mut rect = RECT::default();
        // SAFETY: `self.hwnd.raw()` is valid and `rect` is writable.
        let screen_rect = unsafe { GetWindowRect(self.hwnd.raw(), &mut rect) }
            .ok()
            .map(|()| PixelRect::from(rect));

        EmbeddedWindowInspection {
            hwnd: self.hwnd.as_isize(),
            parent,
            prev_in_z_order,
            screen_rect,
        }
    }
}

impl HasWindowHandle for WallpaperWindow {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, HandleError> {
        let hwnd_nz = NonZeroIsize::new(self.hwnd.as_isize()).ok_or(HandleError::Unavailable)?;
        let mut handle = Win32WindowHandle::new(hwnd_nz);
        handle.hinstance = NonZeroIsize::new(self.hinstance.0 as isize);
        // SAFETY: `self.hwnd` stays alive for at least the lifetime of `&self`.
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

impl HasDisplayHandle for WallpaperWindow {
    fn display_handle(&self) -> std::result::Result<DisplayHandle<'_>, HandleError> {
        let handle = WindowsDisplayHandle::new();
        // SAFETY: `WindowsDisplayHandle` carries no borrowed pointers and is always valid on Win32.
        Ok(unsafe { DisplayHandle::borrow_raw(RawDisplayHandle::Windows(handle)) })
    }
}

/// Synthetic Windows 11 24H2 `Progman` (`WS_EX_NOREDIRECTIONBITMAP`) +
/// `SHELLDLL_DefView` (`WS_EX_LAYERED` child) test harness for automated and
/// sandboxed empirical verification of child-window Z-order, GDI, and `wgpu` swapchains.
#[derive(Debug)]
pub struct Synthetic24h2Host {
    overlay: OwnedHwnd,
    parent: OwnedHwnd,
    _class_guard: WindowClassGuard,
    bounds: PixelRect,
}

impl Synthetic24h2Host {
    /// Creates a top-level `WS_EX_NOREDIRECTIONBITMAP` host window and a `WS_EX_LAYERED`
    /// child overlay window mimicking Windows 11 24H2's Raised Desktop hierarchy.
    pub fn create(bounds: PixelRect) -> Result<Self> {
        // SAFETY: Passing `None` retrieves the `HMODULE` of the current executable.
        let hmodule =
            unsafe { GetModuleHandleW(None) }.map_err(|e| win32_err("GetModuleHandleW", e))?;
        let hinstance = HINSTANCE(hmodule.0);

        let id = CLASS_COUNTER.fetch_add(1, Ordering::Relaxed);
        let class_name_wide = to_wide_null(&format!("FrameRustSynthetic24h2_{id}"));

        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wallpaper_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR::from_raw(class_name_wide.as_ptr()),
            ..Default::default()
        };

        // SAFETY: `wc` points to a valid NUL-terminated class name and `wallpaper_wnd_proc`.
        if unsafe { RegisterClassW(&wc) } == 0 {
            return Err(last_win32_err("RegisterClassW"));
        }
        // SAFETY: `class_name_wide` was just registered against `hinstance`.
        let class_guard = unsafe { WindowClassGuard::new(class_name_wide, hinstance) };

        let parent_title = to_wide_null("SyntheticProgman24H2");
        // SAFETY: Creating a top-level window with `WS_EX_NOREDIRECTIONBITMAP` mirroring 24H2 Progman.
        let raw_parent = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_guard.as_pcwstr(),
                PCWSTR::from_raw(parent_title.as_ptr()),
                WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN,
                bounds.left,
                bounds.top,
                bounds.width() as i32,
                bounds.height() as i32,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| win32_err("CreateWindowExW(SyntheticProgman)", e))?;
        // SAFETY: `raw_parent` is freshly created and exclusively owned here.
        let parent = unsafe { OwnedHwnd::from_raw(raw_parent) };

        let overlay_title = to_wide_null("SyntheticDefView");
        // SAFETY: Create overlay window and reparent into `parent` (matching how Explorer
        // hosts `SHELLDLL_DefView` as a `WS_EX_LAYERED` child under 24H2 `Progman`).
        let raw_overlay = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class_guard.as_pcwstr(),
                PCWSTR::from_raw(overlay_title.as_ptr()),
                WS_POPUP | WS_VISIBLE,
                bounds.left,
                bounds.top,
                bounds.width() as i32,
                bounds.height() as i32,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| win32_err("CreateWindowExW(SyntheticDefView)", e))?;
        // SAFETY: `raw_overlay` is freshly created and exclusively owned here.
        let overlay = unsafe { OwnedHwnd::from_raw(raw_overlay) };

        // SAFETY: Setting layered alpha and reparenting `overlay` into `parent` mirrors 24H2 `SHELLDLL_DefView`.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetLayeredWindowAttributes(
                overlay.raw(),
                COLORREF(0),
                255,
                windows::Win32::UI::WindowsAndMessaging::LWA_ALPHA,
            );
            let style = windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                overlay.raw(),
                windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
            ) as u32;
            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
                overlay.raw(),
                windows::Win32::UI::WindowsAndMessaging::GWL_STYLE,
                ((style & !WS_POPUP.0) | windows::Win32::UI::WindowsAndMessaging::WS_CHILD.0)
                    as isize,
            );
            let _ = windows::Win32::UI::WindowsAndMessaging::SetParent(
                overlay.raw(),
                Some(parent.raw()),
            );
        }

        Ok(Self {
            overlay,
            parent,
            _class_guard: class_guard,
            bounds,
        })
    }

    /// Returns a `DesktopEmbedTarget` pointing to this synthetic 24H2 hierarchy.
    #[must_use]
    pub fn as_embed_target(&self) -> DesktopEmbedTarget {
        DesktopEmbedTarget {
            mode: EmbeddingMode::RaisedDesktopProgmanChild,
            parent_hwnd: self.parent.raw(),
            insert_after_hwnd: Some(self.overlay.raw()),
            snapshot: crate::embed::DesktopHierarchySnapshot {
                progman: self.parent.as_isize(),
                progman_ex_style: WS_EX_NOREDIRECTIONBITMAP.0,
                progman_has_no_redirection_bitmap: true,
                progman_child_defview: Some(self.overlay.as_isize()),
                progman_child_workerw: None,
                top_level_defview_owner: Some((
                    self.parent.as_isize(),
                    "SyntheticProgman24H2".to_string(),
                )),
                classic_sibling_workerw: None,
                progman_rect: Some(self.bounds),
            },
        }
    }

    /// Returns the synthetic `SHELLDLL_DefView` overlay HWND as `isize`.
    #[must_use]
    pub fn overlay_hwnd_isize(&self) -> isize {
        self.overlay.as_isize()
    }

    /// Returns the synthetic `Progman` parent HWND as `isize`.
    #[must_use]
    pub fn parent_hwnd_isize(&self) -> isize {
        self.parent.as_isize()
    }
}

unsafe extern "system" fn wallpaper_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATEANDEAT as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_WINDOWPOSCHANGING => {
            let wp = lparam.0 as *mut WINDOWPOS;
            if !wp.is_null() {
                // SAFETY: `lparam` for `WM_WINDOWPOSCHANGING` is a valid mutable `WINDOWPOS` pointer
                // supplied by Win32 for the duration of this window procedure call.
                unsafe {
                    (*wp).flags |= SWP_NOACTIVATE;
                }
            }
            LRESULT(0)
        }
        _ => {
            // SAFETY: Forwarding unhandled messages to `DefWindowProcW` is standard Win32 contract.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::UI::WindowsAndMessaging::{
        IsWindow, SMTO_NORMAL, SWP_NOSIZE, SWP_NOZORDER, SendMessageTimeoutW, SetWindowPos, WM_NULL,
    };

    use super::*;

    #[test]
    fn a_window_answers_while_the_thread_that_made_it_is_busy() {
        let bounds = PixelRect::new(0, 0, 64, 36);
        let host = Synthetic24h2Host::create(bounds).expect("synthetic host");
        let monitor = MonitorInfo {
            device_name: "SYNTHETIC_DISPLAY1".to_string(),
            handle: 1,
            bounds,
            work_area: bounds,
            dpi_x: 96,
            dpi_y: 96,
            is_primary: true,
        };
        let window = WallpaperWindow::create_embedded(
            monitor,
            &host.as_embed_target(),
            SurfaceCompositionHint::LayeredChild,
        )
        .expect("embedded window");

        let hwnd = window.hwnd_isize();
        let ask = move || {
            // SAFETY: Only waits for the window to answer a message that does nothing.
            unsafe {
                SendMessageTimeoutW(
                    HWND(hwnd as *mut _),
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_NORMAL,
                    2000,
                    None,
                )
            }
            .0
        };
        // This thread does nothing but wait for the other one.
        assert_ne!(std::thread::spawn(ask).join().expect("an answer"), 0);
        drop(window);
        // SAFETY: Only asks whether the window is still there.
        assert!(!unsafe { IsWindow(Some(HWND(hwnd as *mut _))) }.as_bool());
    }

    #[test]
    fn realign_keeps_window_on_its_monitor_when_the_desktop_origin_moves() {
        let bounds = PixelRect::new(0, 0, 640, 360);
        let host = Synthetic24h2Host::create(bounds).expect("synthetic host");
        let target = host.as_embed_target();
        let monitor = MonitorInfo {
            device_name: "SYNTHETIC_DISPLAY1".to_string(),
            handle: 1,
            bounds,
            work_area: bounds,
            dpi_x: 96,
            dpi_y: 96,
            is_primary: true,
        };
        let mut win = WallpaperWindow::create_embedded(
            monitor,
            &target,
            SurfaceCompositionHint::LayeredChild,
        )
        .expect("embedded window");
        assert_eq!(win.inspect_live_state().screen_rect, Some(bounds));
        assert!(!win.realign(&target).expect("realign in place"));

        // A display connected on the left moves the desktop origin, and back when it is removed.
        for origin_x in [-300, 0] {
            // SAFETY: Moves the synthetic parent window owned by `host`.
            unsafe {
                SetWindowPos(
                    target.parent_hwnd,
                    None,
                    origin_x,
                    0,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            }
            .expect("move synthetic parent");
            assert_ne!(win.inspect_live_state().screen_rect, Some(bounds));

            assert!(win.realign(&target).expect("realign after move"));
            assert_eq!(win.inspect_live_state().screen_rect, Some(bounds));
            assert_eq!(win.local_rect(), bounds.relative_to_origin(origin_x, 0));
        }
    }
}
