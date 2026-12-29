#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! `frame-ui` desktop manager entry point.
//!
//! Launches the Wallpaper Engine–inspired library browser, property inspector, display map,
//! settings panel, and persistent Windows system tray supervisor.

use std::path::PathBuf;

use frame_ui::i18n::{tr_fmt, tr_or, translate_backend_message};
use frame_ui::{UiApp, UiAppConfig};

#[cfg(all(windows, not(debug_assertions)))]
fn attach_parent_console_if_cli(args: &[String]) {
    if args
        .iter()
        .any(|a| a == "--help" || a == "-h" || a == "--probe-workshop" || a == "--probe-sources")
    {
        // SAFETY: `AttachConsole(ATTACH_PARENT_PROCESS)` only attaches to an already-existing
        // parent terminal when CLI flags are explicitly passed; it never creates a new CMD window.
        unsafe {
            let _ = windows::Win32::System::Console::AttachConsole(
                windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
            );
        }
    }
}

/// UI language for CLI/fatal text before settings load: Windows UI language, else locale env.
fn cli_language() -> &'static str {
    #[cfg(windows)]
    {
        // SAFETY: reads the current user's configured UI language.
        let lang_id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        return match lang_id & 0x03ff {
            0x0004 => "zh-CN",
            0x001f => "tr",
            0x000a => "es",
            0x0001 => "ar",
            0x0029 => "fa",
            0x000c => "fr",
            0x002a => "vi",
            0x0019 => "ru",
            _ => "en",
        };
    }
    #[cfg(not(windows))]
    {
        for name in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(value) = std::env::var(name) {
                for entry in value.split(':') {
                    match entry.split(['_', '.', '@', '-']).next() {
                        Some("zh") => return "zh-CN",
                        Some("tr") => return "tr",
                        Some("es") => return "es",
                        Some("ar") => return "ar",
                        Some("fa") => return "fa",
                        Some("fr") => return "fr",
                        Some("vi") => return "vi",
                        Some("ru") => return "ru",
                        Some("en" | "C" | "POSIX") => return "en",
                        _ => {}
                    }
                }
            }
        }
        "en"
    }
}

fn init_logging() {
    let dir = frame_ui::logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("frame-rust.log");
    // Cap log file growth on startup so disk usage never exceeds ~2 MiB.
    if let Ok(meta) = std::fs::metadata(&log_path)
        && meta.len() > 2 * 1024 * 1024
    {
        let backup = dir.join("frame-rust.prev.log");
        let _ = std::fs::rename(&log_path, &backup);
    }

    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let writer = std::sync::Mutex::new(file);
        tracing_subscriber::fmt()
            .with_target(false)
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(writer)
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_target(false)
            .with_max_level(tracing::Level::INFO)
            .init();
    }
}

fn install_panic_logging() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("unhandled panic: {info}");
        default_hook(info);
    }));
}

/// The modes a self-update runs the program in. Returns whether this start was one of them.
#[cfg(windows)]
fn run_update_mode() -> bool {
    use frame_ui::update_helper::{HelperRequest, INSTALL_UPDATE_FLAG, run};

    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if let Some(request) = HelperRequest::from_args(&args) {
        run(&request);
        return true;
    }
    if let [flag, msi] = args.as_slice()
        && flag == INSTALL_UPDATE_FLAG
    {
        let program = std::env::current_exe().ok();
        if let Err(err) = frame_ui::updater::launch_detached_msi_upgrade(
            std::path::Path::new(msi),
            std::process::id(),
            program.as_deref(),
        ) {
            eprintln!("{err}");
            std::process::exit(1);
        }
        return true;
    }
    false
}

fn main() {
    // First of all: the helper must not touch the window, the tray or the running instance.
    #[cfg(windows)]
    if run_update_mode() {
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(all(windows, not(debug_assertions)))]
    attach_parent_console_if_cli(&args);

    init_logging();
    install_panic_logging();
    if args.iter().any(|a| a == "--probe-workshop") {
        let q = frame_ui::workshop::WorkshopQuery {
            request: 0,
            sort: args
                .iter()
                .position(|a| a == "--sort")
                .and_then(|i| args.get(i + 1))
                .map_or_else(|| "trend".to_string(), Clone::clone),
            search: String::new(),
            wallpaper_type: String::new(),
            age_rating: "Everyone".to_string(),
            required_tags: Vec::new(),
            hide_anime: false,
            page: 1,
        };
        let res = frame_ui::workshop::fetch_workshop_page(&q, &std::collections::BTreeSet::new());
        if let Some(err) = res.error {
            eprintln!("Workshop probe error: {err}");
            std::process::exit(1);
        }
        println!(
            "Steam Workshop live OK: page={}/{} total={} fetched={}",
            res.page,
            res.total_pages,
            res.total_count,
            res.items.len()
        );
        for item in res.items.iter().take(5) {
            println!(
                "  [{}] {} ({}, subs={})",
                item.id, item.title, item.wallpaper_type, item.subscriptions
            );
        }
        return;
    }
    if args.iter().any(|a| a == "--probe-sources") {
        let mut failed = false;
        for src in ["wallhaven", "nasa", "wikimedia", "motionbgs", "wallsflow"] {
            let q = frame_ui::sources::ExternalSourceQuery {
                request: 0,
                source: src.to_string(),
                search: String::new(),
                sort: if src == "wallhaven" {
                    "toplist".to_string()
                } else {
                    String::new()
                },
                resolution: String::new(),
                hide_anime: false,
                page: 1,
            };
            let res = frame_ui::sources::fetch_external_source_page(
                &q,
                &std::collections::BTreeSet::new(),
            );
            if let Some(err) = res.error {
                eprintln!("[FAIL] {src}: {err}");
                failed = true;
            } else {
                println!(
                    "[OK]   {src}: page={}/{} total={} fetched={}",
                    res.page,
                    res.total_pages,
                    res.total_count,
                    res.items.len()
                );
                for it in res.items.iter().take(2) {
                    println!(
                        "       - [{}] {} ({}, {}, {})",
                        it.id,
                        it.title,
                        it.wallpaper_type,
                        it.resolution.as_deref().unwrap_or("-"),
                        it.license
                    );
                }
            }
        }
        if failed {
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        let language = cli_language();
        let devtools = if cfg!(windows) {
            tr_or(
                language,
                "cli.help.devtoolsWindows",
                "Enable WebView2 DevTools (F12)",
            )
        } else {
            tr_or(
                language,
                "cli.help.devtoolsOther",
                "Enable web developer tools",
            )
        };
        println!(
            "{}",
            tr_fmt(
                language,
                "cli.help",
                "frame-ui — Live Wallpaper Engine Desktop Manager\nUsage: frame-ui [--minimized] [--devtools] [--no-resume] [--seconds N] [--config <path>]\n\nFlags:\n  --minimized      Start directly in the system tray (0 MB UI RAM)\n  --devtools       {devtools}\n  --no-resume      Do not auto-launch the saved default wallpaper on startup\n  --seconds N      Auto-exit after N seconds (for smoke testing)\n  --config <path>  Override settings.json path",
                &[("devtools", devtools)],
            )
        );
        return;
    }

    let config = UiAppConfig {
        start_minimized: args.iter().any(|a| a == "--minimized"),
        devtools: args.iter().any(|a| a == "--devtools"),
        auto_resume: !args.iter().any(|a| a == "--no-resume"),
        max_seconds: parse_u64_flag(&args, "--seconds"),
        config_path: parse_str_flag(&args, "--config").map(PathBuf::from),
    };

    // Enforce single-instance for normal desktop launches: if another frame-rust is already
    // running (even minimized to tray), wake & focus it and exit this duplicate process cleanly.
    let instance_guard = if config.max_seconds.is_none() {
        match frame_ui::instance::SingleInstanceGuard::acquire() {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => {
                tracing::info!(
                    "frame-rust is already running; signaled existing instance to focus"
                );
                return;
            }
            Err(err) => {
                tracing::warn!("single-instance check failed ({err}); continuing launch");
                None
            }
        }
    } else {
        None
    };

    let start_res = UiApp::start(config).map(|app| match instance_guard {
        Some(g) => app.with_single_instance(g),
        None => app,
    });
    match start_res.and_then(UiApp::run) {
        Ok(()) => {}
        Err(err) => {
            tracing::error!("fatal frame-ui error: {err}");
            eprintln!(
                "{}",
                tr_fmt(
                    cli_language(),
                    "fatal.frameUiError",
                    "frame-ui error: {error}",
                    &[("error", &translate_backend_message(cli_language(), &err))]
                )
            );
            #[cfg(all(windows, not(debug_assertions)))]
            show_fatal_error_dialog(&err);
            std::process::exit(1);
        }
    }
}

#[cfg(all(windows, not(debug_assertions)))]
fn show_fatal_error_dialog(err: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::PCWSTR;

    let title: Vec<u16> = "frame-rust\0".encode_utf16().collect();
    let language = cli_language();
    let body_text = tr_fmt(
        language,
        "fatal.couldNotOpenWindow",
        "frame-rust could not open its window:\n\n{error}\n\nMake sure Microsoft Edge WebView2 Runtime is installed and check %LOCALAPPDATA%\\frame-rust\\logs\\frame-rust.log.",
        &[("error", &translate_backend_message(language, err))],
    );
    let body: Vec<u16> = body_text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Both UTF-16 slices are NUL-terminated for the synchronous `MessageBoxW` call.
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR::from_raw(body.as_ptr()),
            PCWSTR::from_raw(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn parse_str_flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}

fn parse_u64_flag(args: &[String], name: &str) -> Option<u64> {
    parse_str_flag(args, name).and_then(|v| v.parse::<u64>().ok())
}
