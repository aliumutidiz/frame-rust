//! Windows screen saver mode.
//!
//! Windows runs a `.scr` file (a renamed `.exe`) with `/s` to start, `/p <hwnd>` to draw the small
//! preview in the Screen Saver Settings dialog, and `/c` to configure. [`run`] opens one black
//! window over every display and lets the regular wallpaper workers draw inside it, so all
//! wallpaper types work and closing this process stops them through the supervisor's Job Object.
//! A window above them shows the loading screen, hides the pointer and receives input.
//!
//! The registry is only written when the user toggles the screen saver in Settings.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use frame_desktop_host::{HostWindow, enable_per_monitor_dpi_awareness, enumerate_monitors};
use frame_scene::AppSettings;
use windows::Win32::Foundation::{
    COLORREF, ERROR_FILE_NOT_FOUND, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows::Win32::Storage::FileSystem::GetShortPathNameW;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWL_EXSTYLE, GetCursorPos, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, HWND_TOPMOST, IsWindow, KillTimer, LWA_ALPHA, MSG,
    RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SPI_GETSCREENSAVETIMEOUT, SPI_SETSCREENSAVEACTIVE, SPI_SETSCREENSAVETIMEOUT, SPIF_SENDCHANGE,
    SPIF_UPDATEINIFILE, SW_SHOW, SW_SHOWNA, SWP_NOACTIVATE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetCursor, SetForegroundWindow, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WM_CLOSE, WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_SETCURSOR,
    WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW, WS_CLIPCHILDREN, WS_EX_LAYERED,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::loading_screen::{LoadingScreen, Phase, Timeline};
use crate::supervisor::WallpaperSupervisor;

const DESKTOP_SUBKEY: &str = r"Control Panel\Desktop";
const SCREENSAVER_VALUE: &str = "SCRNSAVE.EXE";
/// Input is ignored this long after start so the click that launched a preview cannot close it.
const INPUT_GRACE: Duration = Duration::from_millis(700);
const INPUT_POLL: Duration = Duration::from_millis(30);
const ANIMATION_INTERVAL_MS: u32 = 15;
/// Pointer travel (physical pixels) treated as intentional rather than sensor jitter.
const MOUSE_TOLERANCE_PX: i32 = 10;

/// `SC_SCREENSAVE` system command (not exported by the `windows` crate).
const SC_SCREENSAVE: usize = 0xF140;

/// Set once [`INPUT_GRACE`] has passed.
static ARMED: AtomicBool = AtomicBool::new(false);

/// How Windows asked the `.scr` to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreensaverCommand {
    /// `/s`: run fullscreen until the user provides input.
    Run,
    /// `/p <hwnd>`: draw inside the settings dialog's preview box.
    Preview(isize),
    /// `/c`, or no arguments when started from a `.scr`: open the app.
    Configure,
}

/// Parses the arguments Windows passes to screen savers; `None` means a normal app launch.
#[must_use]
pub fn parse_command(args: &[String], is_scr: bool) -> Option<ScreensaverCommand> {
    let Some(first) = args.first() else {
        return is_scr.then_some(ScreensaverCommand::Configure);
    };
    let lower = first.to_ascii_lowercase();
    let rest = lower.strip_prefix('/')?;
    let (verb, inline) = match rest.split_once(':') {
        Some((verb, value)) => (verb, Some(value)),
        None => (rest, None),
    };
    match verb {
        "s" => Some(ScreensaverCommand::Run),
        "c" => Some(ScreensaverCommand::Configure),
        "p" => inline
            .or_else(|| args.get(1).map(String::as_str))
            .and_then(|v| v.trim().parse().ok())
            .map(ScreensaverCommand::Preview),
        _ => None,
    }
}

/// Returns `true` when this process was started from the `.scr` copy.
#[must_use]
pub fn is_scr_process() -> bool {
    std::env::current_exe().is_ok_and(|p| {
        p.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("scr"))
    })
}

/// Runs a screen saver command to completion.
///
/// `wallpaper` overrides the saved screen saver wallpaper.
pub fn run(
    command: ScreensaverCommand,
    config_path: Option<PathBuf>,
    wallpaper: Option<PathBuf>,
) -> Result<(), String> {
    match command {
        ScreensaverCommand::Configure => {
            let exe = std::env::current_exe()
                .map_err(|e| e.to_string())?
                .with_extension("exe");
            std::process::Command::new(exe)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("Failed to open frame-rust: {e}"))
        }
        ScreensaverCommand::Run => {
            let _ = enable_per_monitor_dpi_awareness();
            run_fullscreen(&load_settings(config_path, wallpaper)?)
        }
        ScreensaverCommand::Preview(hwnd) => {
            let _ = enable_per_monitor_dpi_awareness();
            run_preview(hwnd, &load_settings(config_path, wallpaper)?)
        }
    }
}

fn load_settings(
    config_path: Option<PathBuf>,
    wallpaper: Option<PathBuf>,
) -> Result<AppSettings, String> {
    let mut settings =
        AppSettings::load_or_default(&config_path.unwrap_or_else(AppSettings::default_path))?;
    settings.muted |= settings.screensaver.muted;
    if wallpaper.is_some() {
        settings.screensaver.wallpaper_path = wallpaper;
    }
    Ok(settings)
}

/// Picks the wallpaper for each display: the chosen screen saver wallpaper, or whatever the
/// desktop is assigned.
fn assignments(settings: &AppSettings) -> Vec<(String, PathBuf)> {
    if let Some(path) = &settings.screensaver.wallpaper_path
        && path.exists()
    {
        return vec![("default".to_string(), path.clone())];
    }
    let saved = |key: &String, path: &Path| (key.clone(), path.to_path_buf());
    if let Some(default) = settings.monitors.get("default")
        && default.wallpaper_path.exists()
    {
        return vec![saved(&"default".to_string(), &default.wallpaper_path)];
    }
    settings
        .monitors
        .iter()
        .filter(|(_, a)| a.wallpaper_path.exists())
        .map(|(key, a)| saved(key, &a.wallpaper_path))
        .collect()
}

fn run_preview(hwnd: isize, settings: &AppSettings) -> Result<(), String> {
    let mut supervisor = WallpaperSupervisor::for_host_window(HostWindow { hwnd, fit: true });
    let mut settings = settings.clone();
    settings.muted = true;
    if let Some((_, path)) = assignments(&settings).into_iter().next() {
        supervisor.apply(path, None, &settings)?;
    }
    // The dialog destroys its preview window when it closes or restarts the preview.
    // SAFETY: `IsWindow` accepts any handle value and only reports whether it is a live window.
    while unsafe { IsWindow(Some(HWND(hwnd as *mut _))) }.as_bool() {
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn run_fullscreen(settings: &AppSettings) -> Result<(), String> {
    let (backdrop, shield) = create_windows()?;
    // Attached child windows share our input queue, so a hung worker could stall our messages.
    // This thread closes the screen saver even then.
    std::thread::spawn(watch_input);

    let mut supervisor = WallpaperSupervisor::for_host_window(HostWindow {
        hwnd: backdrop.0 as isize,
        fit: false,
    });
    let assigned = assignments(settings);
    for (monitor, path) in &assigned {
        if let Err(err) = supervisor.apply_on_monitor(monitor, path.clone(), None, settings) {
            tracing::warn!("screen saver wallpaper on {monitor} skipped: {err}");
        }
    }

    let (x, y, ..) = virtual_screen();
    let displays: Vec<_> = enumerate_monitors()
        .map(|list| list.iter().map(|m| m.bounds).collect())
        .unwrap_or_default();
    let mut loading = assigned.first().map(|(_, path)| {
        (
            LoadingScreen::new(&displays, (x, y), path),
            Timeline::default(),
        )
    });

    // SAFETY: Both windows are live and owned by this thread.
    unsafe {
        let _ = ShowWindow(shield, SW_SHOW);
        let _ = SetForegroundWindow(shield);
        SetCursor(None);
        if let Some((screen, _)) = &loading {
            screen.paint(shield);
            SetTimer(Some(shield), 1, ANIMATION_INTERVAL_MS, None);
        } else {
            let _ = ShowWindow(backdrop, SW_SHOWNA);
            set_opacity(shield, 1);
        }
    }

    let started = Instant::now();
    let mut msg = MSG::default();
    // SAFETY: Standard message loop on the thread that owns both windows.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            if msg.message == WM_TIMER
                && let Some((screen, timeline)) = &mut loading
            {
                // A worker that failed to start leaves nothing to wait for.
                let ready = supervisor.poll() || supervisor.host_wallpapers_ready();
                match timeline.advance(started.elapsed(), ready) {
                    Phase::Visible(opacity) => {
                        screen.paint_dots(shield);
                        // Never fully transparent, or clicks and the pointer would pass through.
                        set_opacity(shield, opacity.max(1));
                        // The black window may only appear once the loading screen covers it.
                        if opacity == 255 {
                            let _ = ShowWindow(backdrop, SW_SHOWNA);
                        }
                    }
                    Phase::Finished => {
                        set_opacity(shield, 1);
                        let _ = KillTimer(Some(shield), 1);
                        loading = None;
                    }
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

fn set_opacity(hwnd: HWND, opacity: u8) {
    // SAFETY: Called with the layered window owned by this thread.
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), opacity, LWA_ALPHA);
    }
}

/// Ends the process; Windows then closes the Job Object handle, which kills every worker.
fn dismiss(reason: &str) -> ! {
    tracing::info!("screen saver closed: {reason}");
    std::process::exit(0)
}

fn virtual_screen() -> (i32, i32, i32, i32) {
    // SAFETY: `GetSystemMetrics` is a read-only query.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// Creates, without showing them, the black window hosting the wallpapers and the window above it
/// that shows the loading screen and then stays almost invisible to hide the pointer and receive
/// input regardless of what the workers put underneath.
fn create_windows() -> Result<(HWND, HWND), String> {
    let class = wide("FrameRustScreenSaver");
    let title = wide("frame-rust screen saver");
    let (x, y, w, h) = virtual_screen();
    // SAFETY: All strings are NUL-terminated and outlive the calls; both windows are created on
    // this thread and live until the process exits.
    unsafe {
        let hinstance = HINSTANCE(GetModuleHandleW(None).map_err(|e| e.to_string())?.0);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: PCWSTR(class.as_ptr()),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err("Failed to register the screen saver window".to_string());
        }
        let create = |ex_style, owner| {
            CreateWindowExW(
                WS_EX_TOPMOST | ex_style,
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP | WS_CLIPCHILDREN,
                x,
                y,
                w,
                h,
                owner,
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| format!("Failed to create the screen saver window: {e}"))
        };
        let backdrop = create(Default::default(), None)?;
        // Owned windows always stay above their owner.
        let shield = create(WS_EX_LAYERED, Some(backdrop))?;
        set_opacity(shield, 1);
        Ok((backdrop, shield))
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
        | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
            if ARMED.load(Ordering::Acquire) =>
        {
            dismiss(&format!("window message 0x{msg:X}"))
        }
        WM_CLOSE => dismiss("close requested"),
        // Keep the loading artwork; only the black host window needs its background.
        WM_ERASEBKGND if is_layered(hwnd) => LRESULT(1),
        WM_SETCURSOR => {
            // SAFETY: Clearing the cursor has no preconditions.
            unsafe { SetCursor(None) };
            LRESULT(1)
        }
        // Do not start a second screen saver on top of this one.
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) == SC_SCREENSAVE => LRESULT(0),
        WM_DISPLAYCHANGE => {
            let (x, y, w, h) = virtual_screen();
            // SAFETY: `hwnd` is the live window receiving this message.
            unsafe {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
            }
            LRESULT(0)
        }
        // SAFETY: Forwarding unhandled messages is the standard window procedure contract.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn is_layered(hwnd: HWND) -> bool {
    // SAFETY: Read-only style query.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    style & WS_EX_LAYERED.0 != 0
}

fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    // SAFETY: `p` is a valid out-pointer.
    unsafe { GetCursorPos(&mut p) }.ok().map(|()| (p.x, p.y))
}

fn moved_enough(from: (i32, i32), to: (i32, i32)) -> bool {
    (to.0 - from.0).abs() > MOUSE_TOLERANCE_PX || (to.1 - from.1).abs() > MOUSE_TOLERANCE_PX
}

/// Polls the pointer, mouse buttons and keyboard, and ends the process on real input.
fn watch_input() {
    std::thread::sleep(INPUT_GRACE);
    let is_down = |vk: i32| {
        // SAFETY: `GetAsyncKeyState` is a read-only query for any virtual-key code.
        unsafe { GetAsyncKeyState(vk) as u16 & 0x8000 != 0 }
    };
    let mut origin = cursor_pos();
    let mut down: Vec<bool> = (1..=254).map(is_down).collect();
    ARMED.store(true, Ordering::Release);
    loop {
        std::thread::sleep(INPUT_POLL);
        match (origin, cursor_pos()) {
            (Some(from), Some(to)) if moved_enough(from, to) => dismiss("pointer moved"),
            (None, now) => origin = now,
            _ => {}
        }
        for (vk, was_down) in (1..=254).zip(down.iter_mut()) {
            let now = is_down(vk);
            if now && !*was_down {
                // Which key it was is deliberately not logged.
                dismiss("key or button pressed");
            }
            *was_down = now;
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Path of the `.scr` copy kept beside `exe`, so it finds `bin\frame-tools.exe` the same way.
fn scr_path_for(exe: &Path) -> PathBuf {
    exe.with_extension("scr")
}

/// Copies `exe` to `scr` unless an identical copy is already there.
fn refresh_scr_copy(exe: &Path, scr: &Path) -> Result<(), String> {
    let stamp = |p: &Path| std::fs::metadata(p).and_then(|m| Ok((m.len(), m.modified()?)));
    // `fs::copy` keeps the modified time on Windows.
    if let (Ok(a), Ok(b)) = (stamp(exe), stamp(scr))
        && a == b
    {
        return Ok(());
    }
    std::fs::copy(exe, scr)
        .map(|_| ())
        .map_err(|e| format!("Failed to create {}: {e}", scr.display()))
}

/// Windows starts screen savers from an unquoted command line, so prefer a path without spaces.
fn path_without_spaces(path: &Path) -> String {
    let long = path.to_string_lossy().into_owned();
    if !long.contains(' ') {
        return long;
    }
    let input = wide(&long);
    let mut buf = vec![0u16; 1024];
    // SAFETY: `input` is NUL-terminated and `buf` is writable for its full length.
    let len = unsafe { GetShortPathNameW(PCWSTR(input.as_ptr()), Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return long;
    }
    String::from_utf16_lossy(&buf[..len])
}

fn registered_path() -> Option<PathBuf> {
    let (subkey, name) = (wide(DESKTOP_SUBKEY), wide(SCREENSAVER_VALUE));
    let mut buf = vec![0u16; 1024];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: Strings are NUL-terminated and `buf` is writable for `bytes` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status.is_err() {
        return None;
    }
    let value = String::from_utf16_lossy(&buf[..(bytes as usize / 2).min(buf.len())]);
    let value = value.trim_end_matches('\0').trim();
    (!value.is_empty()).then(|| PathBuf::from(value))
}

/// Compares paths after resolving short names, case and relative parts.
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn is_registered(scr: &Path) -> bool {
    registered_path().is_some_and(|p| same_file(&p, scr))
}

/// Makes frame-rust the current user's Windows screen saver, or removes it.
///
/// Turning it off leaves a different screen saver chosen in Windows untouched.
pub fn set_enabled(enabled: bool, timeout_minutes: u32) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let scr = scr_path_for(&exe);
    let (subkey, name) = (wide(DESKTOP_SUBKEY), wide(SCREENSAVER_VALUE));
    if !enabled {
        if is_registered(&scr) {
            // SAFETY: Both strings are NUL-terminated.
            let status = unsafe {
                RegDeleteKeyValueW(
                    HKEY_CURRENT_USER,
                    PCWSTR(subkey.as_ptr()),
                    PCWSTR(name.as_ptr()),
                )
            };
            if status.is_err() && status != ERROR_FILE_NOT_FOUND {
                return Err(format!("Failed to turn off the screen saver: {status:?}"));
            }
        }
        return Ok(());
    }

    refresh_scr_copy(&exe, &scr)?;
    let value = wide(&path_without_spaces(&scr));
    // SAFETY: Strings are NUL-terminated; the size covers `value` including its terminator.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(name.as_ptr()),
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            (value.len() * 2) as u32,
        )
    };
    if status.is_err() {
        return Err(format!("Failed to turn on the screen saver: {status:?}"));
    }
    let persist = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(SPIF_UPDATEINIFILE.0 | SPIF_SENDCHANGE.0);
    // SAFETY: Both actions take their value in `uiParam` and ignore `pvParam`.
    unsafe {
        SystemParametersInfoW(
            SPI_SETSCREENSAVETIMEOUT,
            timeout_minutes * 60,
            None,
            persist,
        )
        .and_then(|()| SystemParametersInfoW(SPI_SETSCREENSAVEACTIVE, 1, None, persist))
    }
    .map_err(|e| format!("Failed to apply the screen saver timeout: {e}"))
}

/// Updates the saved toggle and timeout from Windows, which can also change them, and replaces an
/// outdated `.scr` copy after an app update. Never writes to the registry.
pub fn reconcile_on_launch(settings: &mut AppSettings) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let scr = scr_path_for(&exe);
    settings.screensaver.enabled = is_registered(&scr);
    if !settings.screensaver.enabled {
        return;
    }
    if let Err(err) = refresh_scr_copy(&exe, &scr) {
        tracing::warn!("screen saver copy not updated: {err}");
    }
    let mut seconds = 0u32;
    // SAFETY: `SPI_GETSCREENSAVETIMEOUT` writes one `u32` to `pvParam`.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETSCREENSAVETIMEOUT,
            0,
            Some(std::ptr::from_mut(&mut seconds).cast()),
            Default::default(),
        )
    };
    if read.is_ok() && seconds >= 60 {
        settings.screensaver.timeout_minutes = seconds / 60;
    }
}

/// Starts the screen saver with `wallpaper` right away from the running app.
pub fn preview_now(wallpaper: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe)
        .arg("/s")
        .arg("--wallpaper")
        .arg(wallpaper)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to start the screen saver: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_windows_screen_saver_arguments() {
        use ScreensaverCommand::{Configure, Preview, Run};
        assert_eq!(parse_command(&args(&["/s"]), true), Some(Run));
        assert_eq!(parse_command(&args(&["/S"]), true), Some(Run));
        assert_eq!(
            parse_command(&args(&["/p", "1234"]), true),
            Some(Preview(1234))
        );
        assert_eq!(
            parse_command(&args(&["/p:1234"]), true),
            Some(Preview(1234))
        );
        assert_eq!(parse_command(&args(&["/c:5678"]), true), Some(Configure));
        assert_eq!(parse_command(&[], true), Some(Configure));
    }

    #[test]
    fn normal_launches_are_not_screen_saver_commands() {
        assert_eq!(parse_command(&[], false), None);
        assert_eq!(parse_command(&args(&["--minimized"]), false), None);
        assert_eq!(parse_command(&args(&["-h"]), false), None);
        assert_eq!(parse_command(&args(&["/p"]), true), None);
        assert_eq!(parse_command(&args(&["/p", "junk"]), true), None);
    }

    #[test]
    fn wallpaper_panel_messages_deserialize() {
        use crate::ipc::UiRequest;
        let json = r#"{"cmd":"setScreensaver","enabled":true,"timeout_minutes":5,"wallpaper_path":null,"muted":true}"#;
        assert!(matches!(
            serde_json::from_str(json),
            Ok(UiRequest::SetScreensaver {
                enabled: true,
                timeout_minutes: 5,
                wallpaper_path: None,
                muted: true,
            })
        ));
        assert!(matches!(
            serde_json::from_str(r#"{"cmd":"previewScreensaver","path":"C:\\wp"}"#),
            Ok(UiRequest::PreviewScreensaver { path }) if path == "C:\\wp"
        ));
    }

    #[test]
    fn pointer_jitter_is_ignored() {
        assert!(!moved_enough((100, 100), (104, 97)));
        assert!(moved_enough((100, 100), (100, 111)));
        assert!(moved_enough((100, 100), (80, 100)));
    }

    #[test]
    fn chosen_wallpaper_wins_and_missing_one_falls_back_to_desktop() {
        let here = std::env::temp_dir();
        let mut settings = AppSettings::default();
        settings.set_monitor_wallpaper("default".to_string(), here.clone());
        assert_eq!(
            assignments(&settings),
            vec![("default".to_string(), here.clone())]
        );

        let chosen = std::env::current_exe().expect("test exe path");
        settings.screensaver.wallpaper_path = Some(chosen.clone());
        assert_eq!(
            assignments(&settings),
            vec![("default".to_string(), chosen)]
        );

        settings.screensaver.wallpaper_path = Some(here.join("frame-rust-does-not-exist"));
        assert_eq!(assignments(&settings), vec![("default".to_string(), here)]);
    }

    #[test]
    fn scr_copy_is_created_and_refreshed_when_the_app_changes() {
        let dir = std::env::temp_dir().join(format!("frame-rust-scr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let exe = dir.join("app.exe");
        let scr = scr_path_for(&exe);
        std::fs::write(&exe, b"one").expect("write exe");
        refresh_scr_copy(&exe, &scr).expect("first copy");
        assert_eq!(std::fs::read(&scr).expect("read scr"), b"one");
        std::fs::write(&exe, b"three").expect("update exe");
        refresh_scr_copy(&exe, &scr).expect("second copy");
        assert_eq!(std::fs::read(&scr).expect("read scr"), b"three");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
