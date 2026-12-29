//! Windows desktop picture and virtual desktop notifications.
use std::path::{Path, PathBuf};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0},
    System::{
        Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, KEY_QUERY_VALUE, REG_NOTIFY_CHANGE_LAST_SET,
            RRF_RT_REG_BINARY, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW,
        },
        Threading::CreateEventW,
    },
    UI::WindowsAndMessaging::{
        MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, QS_ALLINPUT, SPI_GETCLIENTAREAANIMATION,
        SPI_GETDESKWALLPAPER, SystemParametersInfoW,
    },
};
use windows::core::{Owned, w};

/// Returns the cache directory for generated static still frames and backup copies.
#[must_use]
pub fn static_sync_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("frame-rust").join("static-sync")
}

/// Read-only watch for virtual desktop changes on the calling thread.
pub struct DesktopChanges {
    key: Owned<HKEY>,
    event: Owned<HANDLE>,
    current: [u8; 16],
}

impl DesktopChanges {
    pub fn watch() -> Option<Self> {
        let mut key = HKEY::default();
        // SAFETY: Successful calls transfer ownership of the key and event.
        let (key, event) = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops"),
                None,
                KEY_QUERY_VALUE | KEY_NOTIFY,
                &mut key,
            )
            .ok()
            .ok()?;
            (
                Owned::new(key),
                Owned::new(CreateEventW(None, false, false, None).ok()?),
            )
        };
        let mut watch = Self {
            key,
            event,
            current: [0; 16],
        };
        watch.current = watch.arm()?;
        Some(watch)
    }

    fn arm(&self) -> Option<[u8; 16]> {
        let mut id = [0u8; 16];
        let mut len = 16;
        // SAFETY: Both handles outlive the async notification. The registry
        // writes at most len bytes into id during the synchronous read.
        unsafe {
            RegNotifyChangeKeyValue(
                *self.key,
                false,
                REG_NOTIFY_CHANGE_LAST_SET,
                Some(*self.event),
                true,
            )
            .ok()
            .ok()?;
            RegGetValueW(
                *self.key,
                None,
                w!("CurrentVirtualDesktop"),
                RRF_RT_REG_BINARY,
                None,
                Some(id.as_mut_ptr().cast()),
                Some(&mut len),
            )
            .ok()
            .ok()?;
        }
        (len == 16).then_some(id)
    }

    /// Wait for a desktop change, a window message, or the timeout. None retires a broken watch.
    pub fn wait(&mut self, timeout: u32) -> Option<bool> {
        // SAFETY: The event belongs to this watch and stays alive throughout the wait.
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(&[*self.event]),
                timeout,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if result == WAIT_FAILED {
            return None;
        }
        if result != WAIT_OBJECT_0 {
            return Some(false);
        }
        let id = self.arm()?;
        Some(std::mem::replace(&mut self.current, id) != id)
    }
}

/// The file of the picture Windows shows on the desktop.
pub fn windows_wallpaper() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: buf has the advertised capacity in UTF-16 code units.
    unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr().cast()),
            Default::default(),
        )
        .ok()?;
    }
    let path = String::from_utf16(&buf[..buf.iter().position(|v| *v == 0)?]).ok()?;
    (!path.trim().is_empty()).then(|| PathBuf::from(path.trim()))
}

/// Only dissolve from Frame's still, respecting the Windows animation preference.
pub fn transition_picture() -> Option<PathBuf> {
    let mut enabled = 0i32;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL.
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut i32).cast()),
            Default::default(),
        )
        .ok()?;
    }
    if enabled == 0 {
        return None;
    }
    windows_wallpaper().filter(|p| is_frame_still(p, &static_sync_dir()))
}

/// Whether a Windows picture belongs to Frame's generated desktop stills.
pub fn is_frame_still(path: &Path, cache: &Path) -> bool {
    path.parent()
        .is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(cache.as_os_str()))
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("still_"))
}

#[test]
fn only_dissolve_from_a_generated_desktop_picture() {
    let cache = Path::new(r"C:\Frame\static-sync");
    assert!(is_frame_still(
        Path::new(r"c:\frame\static-sync\still_default_4.jpg"),
        cache
    ));
    for path in [
        r"C:\Photos\still_default_4.jpg",
        r"C:\Frame\static-sync\backup_lockscreen.jpg",
        r"C:\Frame\static-sync-old\still_default_4.jpg",
        "",
    ] {
        assert!(!is_frame_still(Path::new(path), cache));
    }
}
