//! Windows 11 Task View caches a picture per virtual desktop, separately from
//! IDesktopWallpaper's physical monitor settings. Only use the known shell ABI.
//! An unsupported shell must leave ordinary monitor sync working.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, IServiceProvider};
use windows::Win32::UI::Shell::Common::IObjectArray;
use windows::core::{
    GUID, HRESULT, HSTRING, IUnknown_Vtbl, Interface, Result, imp::define_interface,
};

const SHELL: GUID = GUID::from_u128(0xc2f03a33_21f5_47fa_b4bb_156362a2f239);
const DESKTOP_SERVICE: GUID = GUID::from_u128(0xc5e0cdca_7b6e_41b2_9fc4_d93975cc467b);

// Windows 11 24H2. Keep unused slots opaque, never call them or substitute
// an older IID: switching desktops has changed the layout across releases.
define_interface!(Manager, ManagerVtbl, 0x53f5ca0b_158f_4124_900c_057158060b27);
#[repr(C)]
pub struct ManagerVtbl {
    base: IUnknown_Vtbl,
    before_get_desktops: [usize; 4],
    desktops: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    before_set_wallpaper: [usize; 9],
    set_wallpaper: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        std::mem::ManuallyDrop<HSTRING>,
    ) -> HRESULT,
}

define_interface!(Desktop, DesktopVtbl, 0x3f07f4be_b107_441a_af0f_39d82529072c);
#[repr(C)]
pub struct DesktopVtbl {
    base: IUnknown_Vtbl,
    before_wallpaper: [usize; 3],
    wallpaper: unsafe extern "system" fn(*mut c_void, *mut HSTRING) -> HRESULT,
}

fn supported_build(build: u32) -> bool {
    // Earlier shells reused this manager IID with a different setter slot.
    matches!(build, 26100 | 26200 | 28000)
}

fn shell_supported() -> bool {
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32;
    }
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: The buffer is writable and its size matches OSVERSIONINFOW.
    unsafe { RtlGetVersion(&mut info) == 0 && supported_build(info.dwBuildNumber) }
}

#[test]
fn unknown_shell_layouts_are_skipped() {
    assert!(!supported_build(22631));
    assert!(!supported_build(29000));
    assert!(supported_build(28000));
}

fn pictures() -> Result<(Manager, Vec<(Desktop, PathBuf)>)> {
    if !shell_supported() {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_NOTIMPL,
        ));
    }
    // SAFETY: Called on the sync STA. QueryService and GetAt require the exact
    // interface IDs above. The returned array and HSTRINGs transfer ownership.
    unsafe {
        let shell: IServiceProvider = CoCreateInstance(&SHELL, None, CLSCTX_LOCAL_SERVER)?;
        let manager: Manager = shell.QueryService(&DESKTOP_SERVICE)?;
        let mut raw = std::ptr::null_mut();
        (manager.vtable().desktops)(manager.as_raw(), &mut raw).ok()?;
        if raw.is_null() {
            return Err(windows::core::Error::empty());
        }
        let desktops = IObjectArray::from_raw(raw);
        let mut entries = Vec::new();
        for index in 0..desktops.GetCount()? {
            let desktop: Desktop = desktops.GetAt(index)?;
            let mut path = HSTRING::new();
            (desktop.vtable().wallpaper)(desktop.as_raw(), &mut path).ok()?;
            entries.push((desktop, PathBuf::from(path.to_os_string())));
        }
        Ok((manager, entries))
    }
}

#[test]
#[ignore = "requires an interactive Windows 11 shell"]
fn inspect_task_view() {
    let _sta = super::ComGuard::init_sta();
    let (_, entries) = pictures().unwrap();
    assert!(!entries.is_empty());
    for (_, path) in entries {
        eprintln!("Task View picture: {}", path.display());
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

fn should_update(current: &Path, original: &Path, target: &Path, cache: &Path) -> bool {
    if same(current, target) {
        return false;
    }
    // Leave custom desktop pictures alone, including any set while Frame ran.
    same(current, original)
        || (current.parent().is_some_and(|p| same(p, cache))
            && current
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("still_")))
}

pub(super) fn plan(
    original: &Path,
    target: &Path,
    cache: &Path,
) -> Result<Option<impl FnOnce() -> Result<()>>> {
    let (manager, entries) = pictures()?;
    if entries.len() < 2 && !same(original, target) {
        return Ok(None);
    }
    let entries: Vec<_> = entries
        .into_iter()
        .filter(|(_, current)| should_update(current, original, target, cache))
        .collect();
    if entries.is_empty() {
        return Ok(None);
    }
    let path = HSTRING::from(target.as_os_str());
    Ok(Some(move || {
        let mut result = Ok(());
        for (desktop, _) in entries {
            // SAFETY: Both interfaces came from this STA's shell service. The
            // HSTRING is borrowed by SetDesktopWallpaper only for this call.
            let hr = unsafe {
                (manager.vtable().set_wallpaper)(
                    manager.as_raw(),
                    desktop.as_raw(),
                    std::mem::ManuallyDrop::new(std::ptr::read(&path)),
                )
            };
            result = result.and(hr.ok());
        }
        result
    }))
}

#[test]
fn sync_and_restore_preserve_individually_chosen_pictures() {
    let original = Path::new(r"C:\pictures\original.jpg");
    let cache = Path::new(r"C:\Frame\static-sync");
    let next = cache.join("still_default_4.jpg");
    let old = cache.join("still_default_3.png");
    assert!(should_update(
        Path::new(r"c:\Pictures\Original.jpg"),
        original,
        &next,
        cache
    ));
    assert!(should_update(&old, original, &next, cache));
    assert!(!should_update(&next, original, &next, cache));
    assert!(should_update(&next, original, original, cache));
    for other in [
        Path::new(""),
        Path::new(r"C:\pictures\still_default_4.jpg"),
        &cache.join("backup_lockscreen.jpg"),
    ] {
        assert!(!should_update(other, original, &next, cache));
        assert!(!should_update(other, original, original, cache));
    }
}
