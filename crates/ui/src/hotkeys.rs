//! System-wide Windows global hotkeys (`RegisterHotKey` / `UnregisterHotKey`) hosted on a
//! dedicated hidden `HWND_MESSAGE` window so shortcuts remain active even when `frame-ui` is
//! closed to the system tray.
//!
//! Default bindings:
//! - `Ctrl+Alt+P` — Pause / Resume wallpaper
//! - `Ctrl+Alt+M` — Mute / Unmute wallpaper audio
//! - `Ctrl+Alt+N` — Next wallpaper (active playlist / favorites / library)
//! - `Ctrl+Alt+R` — Play again; only taken while a wallpaper is set to stop (#94).
//!   `Ctrl+Alt+Shift+R` does the same, for when another program holds the first.
//!
//! The user's own shortcuts (`frame_scene::Shortcut`) come on top of these.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetWindowLongPtrW, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SetWindowLongPtrW, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_HOTKEY, WNDCLASSW,
};
use windows::core::PCWSTR;

const HOTKEY_ID_TOGGLE_PAUSE: i32 = 1;
const HOTKEY_ID_TOGGLE_MUTE: i32 = 2;
const HOTKEY_ID_NEXT_WALLPAPER: i32 = 3;
const HOTKEY_ID_REPLAY: i32 = 4;
const HOTKEY_ID_REPLAY_SHIFT: i32 = 5;
/// Ids from here up are the user's own shortcuts, in the order of the settings.
const HOTKEY_ID_CUSTOM: i32 = 100;

const VK_M: u32 = 0x4D;
const VK_N: u32 = 0x4E;
const VK_P: u32 = 0x50;
const VK_R: u32 = 0x52;

static NEXT_HOTKEY_CLASS_ID: AtomicUsize = AtomicUsize::new(1);

/// Action triggered by a registered Windows global hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    /// `Ctrl+Alt+P`: Pause / Resume active wallpaper.
    TogglePause,
    /// `Ctrl+Alt+M`: Mute / Unmute global wallpaper audio.
    ToggleMute,
    /// `Ctrl+Alt+N`: Advance to next wallpaper in active playlist or library.
    NextWallpaper,
    /// `Ctrl+Alt+R`: Play a video that has a limit from the beginning.
    Replay,
    /// The user's own shortcut with this position in the settings.
    Custom(usize),
}

/// RAII manager for global hotkeys owned by a hidden `HWND_MESSAGE` window.
pub struct GlobalHotkeys {
    hwnd: HWND,
    hinstance: HINSTANCE,
    class_name_wide: Vec<u16>,
    registered_ids: Vec<i32>,
    /// The user's own shortcuts as last asked for, which their ids count into.
    custom: Vec<String>,
    queue: Box<RefCell<VecDeque<HotkeyAction>>>,
}

impl GlobalHotkeys {
    /// Creates a hidden message-only window and registers `Ctrl+Alt+P`, `Ctrl+Alt+M`, and
    /// `Ctrl+Alt+N`. Individual conflicts with other apps are logged and skipped without failing.
    pub fn register_default(_language: &str) -> Result<Self, String> {
        // SAFETY: `GetModuleHandleW(None)` retrieves the current executable's module handle.
        let hmodule = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW(hotkeys) failed: {e}"))?;
        let hinstance = HINSTANCE(hmodule.0);

        let id = NEXT_HOTKEY_CLASS_ID.fetch_add(1, Ordering::Relaxed);
        let class_name_wide: Vec<u16> = format!("FrameRustHotkeyWin_{id}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let wc = WNDCLASSW {
            lpfnWndProc: Some(hotkey_wnd_proc),
            hInstance: hinstance,
            lpszClassName: PCWSTR::from_raw(class_name_wide.as_ptr()),
            ..Default::default()
        };
        // SAFETY: `wc` holds a valid `hotkey_wnd_proc` and NUL-terminated UTF-16 class name.
        if unsafe { RegisterClassW(&wc) } == 0 {
            return Err("RegisterClassW(hotkeys) failed".to_string());
        }

        // SAFETY: Creates a hidden `HWND_MESSAGE` window for receiving `WM_HOTKEY`.
        let hwnd = match unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR::from_raw(class_name_wide.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinstance),
                None,
            )
        } {
            Ok(h) => h,
            Err(e) => {
                // SAFETY: Unregistering class just registered above on window creation failure.
                unsafe {
                    let _ = UnregisterClassW(
                        PCWSTR::from_raw(class_name_wide.as_ptr()),
                        Some(hinstance),
                    );
                }
                return Err(format!("CreateWindowExW(hotkeys) failed: {e}"));
            }
        };

        let queue = Box::new(RefCell::new(VecDeque::new()));
        let ptr = (&*queue) as *const RefCell<VecDeque<HotkeyAction>> as isize;
        // SAFETY: `queue` is heap-boxed with a stable address until `Drop` clears `GWLP_USERDATA`
        // and destroys `hwnd`.
        unsafe {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
        }

        let mods: HOT_KEY_MODIFIERS = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let mut registered_ids = Vec::with_capacity(3);
        for (hk_id, vk, label) in [
            (HOTKEY_ID_TOGGLE_PAUSE, VK_P, "Ctrl+Alt+P"),
            (HOTKEY_ID_TOGGLE_MUTE, VK_M, "Ctrl+Alt+M"),
            (HOTKEY_ID_NEXT_WALLPAPER, VK_N, "Ctrl+Alt+N"),
        ] {
            // SAFETY: `hwnd` is a valid window owned by this thread; paired with `UnregisterHotKey` in `Drop`.
            if unsafe { RegisterHotKey(Some(hwnd), hk_id, mods, vk) }.is_ok() {
                registered_ids.push(hk_id);
            } else {
                tracing::debug!("global hotkey {label} already in use by another app; skipping");
            }
        }

        Ok(Self {
            hwnd,
            hinstance,
            class_name_wide,
            registered_ids,
            custom: Vec::new(),
            queue,
        })
    }

    /// Takes or gives back the replay shortcuts. They are only held while some wallpaper needs
    /// them, so other programs keep them otherwise.
    pub fn set_replay(&mut self, wanted: bool) {
        let base: HOT_KEY_MODIFIERS = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        for (hk_id, mods, label) in [
            (HOTKEY_ID_REPLAY, base, "Ctrl+Alt+R"),
            (HOTKEY_ID_REPLAY_SHIFT, base | MOD_SHIFT, "Ctrl+Alt+Shift+R"),
        ] {
            let held = self.registered_ids.contains(&hk_id);
            if wanted && !held {
                // SAFETY: `hwnd` is this thread's window; released here or in `Drop`.
                if unsafe { RegisterHotKey(Some(self.hwnd), hk_id, mods, VK_R) }.is_ok() {
                    self.registered_ids.push(hk_id);
                } else {
                    tracing::debug!(
                        "global hotkey {label} already in use by another app; skipping"
                    );
                }
            } else if !wanted && held {
                // SAFETY: registered on this window above.
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), hk_id);
                }
                self.registered_ids.retain(|&id| id != hk_id);
            }
        }
    }

    /// Holds the user's own shortcuts instead of the ones held before, and returns those that
    /// another program already has.
    pub fn set_custom(&mut self, keys: &[String]) -> Vec<String> {
        for &hk_id in self
            .registered_ids
            .iter()
            .filter(|&&id| id >= HOTKEY_ID_CUSTOM)
        {
            // SAFETY: registered on this window below.
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), hk_id);
            }
        }
        self.registered_ids.retain(|&id| id < HOTKEY_ID_CUSTOM);
        self.custom = keys.to_vec();
        let mut taken = Vec::new();
        for (hk_id, text) in (HOTKEY_ID_CUSTOM..).zip(keys) {
            let Some(parsed) = frame_scene::parse_shortcut(text) else {
                continue;
            };
            let mut mods = MOD_NOREPEAT;
            for (wanted, modifier) in [
                (parsed.ctrl, MOD_CONTROL),
                (parsed.alt, MOD_ALT),
                (parsed.shift, MOD_SHIFT),
            ] {
                if wanted {
                    mods |= modifier;
                }
            }
            // SAFETY: `hwnd` is this thread's window; released above or in `Drop`.
            if unsafe { RegisterHotKey(Some(self.hwnd), hk_id, mods, parsed.key) }.is_ok() {
                self.registered_ids.push(hk_id);
            } else {
                taken.push(text.clone());
            }
        }
        taken
    }

    /// The keys of the user's shortcut that [`HotkeyAction::Custom`] counts with `at`.
    #[must_use]
    pub fn custom_keys(&self, at: usize) -> Option<&str> {
        self.custom.get(at).map(String::as_str)
    }

    /// Pumps pending `WM_HOTKEY` messages (non-blocking) and drains queued [`HotkeyAction`]s.
    pub fn poll_actions(&mut self) -> Vec<HotkeyAction> {
        let mut msg = MSG::default();
        // SAFETY: `PeekMessageW` scoped to our owned hidden `hwnd` drains only hotkey messages.
        unsafe {
            while PeekMessageW(&mut msg, Some(self.hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        self.queue.borrow_mut().drain(..).collect()
    }
}

impl Drop for GlobalHotkeys {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            for &hk_id in &self.registered_ids {
                // SAFETY: Unregisters every hotkey previously registered on `self.hwnd`.
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), hk_id);
                }
            }
            // Clear `GWLP_USERDATA` before destroying `hwnd` so `hotkey_wnd_proc` cannot access `queue`.
            // SAFETY: `self.hwnd` is still valid until `DestroyWindow` runs on the next line.
            unsafe {
                let _ = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
        // SAFETY: `class_name_wide` was registered against `self.hinstance` in `register_default`.
        unsafe {
            let _ = UnregisterClassW(
                PCWSTR::from_raw(self.class_name_wide.as_ptr()),
                Some(self.hinstance),
            );
        }
    }
}

unsafe extern "system" fn hotkey_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_HOTKEY {
        // SAFETY: `GWLP_USERDATA` stores a live `*const RefCell<VecDeque<HotkeyAction>>` cleared in `Drop`.
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) }
            as *const RefCell<VecDeque<HotkeyAction>>;
        if !ptr.is_null() {
            let action = match wparam.0 as i32 {
                HOTKEY_ID_TOGGLE_PAUSE => Some(HotkeyAction::TogglePause),
                HOTKEY_ID_TOGGLE_MUTE => Some(HotkeyAction::ToggleMute),
                HOTKEY_ID_NEXT_WALLPAPER => Some(HotkeyAction::NextWallpaper),
                HOTKEY_ID_REPLAY | HOTKEY_ID_REPLAY_SHIFT => Some(HotkeyAction::Replay),
                id if id >= HOTKEY_ID_CUSTOM => {
                    Some(HotkeyAction::Custom((id - HOTKEY_ID_CUSTOM) as usize))
                }
                _ => None,
            };
            if let Some(act) = action {
                // SAFETY: Pointer is non-null and alive while `GlobalHotkeys` exists.
                let q = unsafe { &*ptr };
                if let Ok(mut guard) = q.try_borrow_mut() {
                    guard.push_back(act);
                }
            }
            return LRESULT(0);
        }
    }
    // SAFETY: Standard Win32 fallback window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

    #[test]
    fn own_shortcuts_are_held_reported_as_taken_and_dispatched() {
        let keys = vec!["Ctrl+Alt+Shift+F23".to_string()];
        let (Ok(mut first), Ok(mut second)) = (
            GlobalHotkeys::register_default("en"),
            GlobalHotkeys::register_default("en"),
        ) else {
            return;
        };
        if !first.set_custom(&keys).is_empty() {
            return; // another program on this machine has it
        }
        assert_eq!(second.set_custom(&keys), keys);
        // SAFETY: posts to the window `first` owns on this thread, as Windows does for a hotkey.
        unsafe {
            PostMessageW(
                Some(first.hwnd),
                WM_HOTKEY,
                WPARAM(HOTKEY_ID_CUSTOM as usize),
                LPARAM(0),
            )
        }
        .expect("post");
        assert_eq!(first.poll_actions(), [HotkeyAction::Custom(0)]);
        assert_eq!(first.custom_keys(0), Some(keys[0].as_str()));
        // Given up by the first, the keys are free for the second.
        assert!(first.set_custom(&[]).is_empty());
        assert!(second.set_custom(&keys).is_empty());
    }

    #[test]
    fn global_hotkeys_register_poll_and_drop_cleanly() {
        if let Ok(mut hk) = GlobalHotkeys::register_default("en") {
            assert!(hk.poll_actions().is_empty());
        }
    }
}
