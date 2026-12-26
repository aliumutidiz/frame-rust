//! Phase 5 CLI subcommands:
//! - `list-library`: discover Steam Workshop (`431960`), WE default presets, and custom wallpapers.
//! - `show-config`: inspect persistent `%APPDATA%\frame-rust\settings.json`.
//! - `run-app`: launch and embed an Application (`type: "application"`) wallpaper behind icons.
//! - `run-wallpaper`: unified launcher that resolves a Workshop ID, title, folder, file, or
//!   saved config assignment, dispatches Scene/Video/Web/Application automatically, and attaches
//!   the native Windows system tray menu.

use std::collections::HashMap;
#[cfg(any(windows, target_os = "linux"))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::time::{Duration, Instant};

#[cfg(windows)]
use frame_desktop_host::{
    AppWallpaperConfig, DesktopHost, DesktopHostConfig, EmbeddedAppWallpaper, FullscreenPauseScope,
    PausePolicy, SurfaceCompositionHint, SystemTrayIcon, TrayCommand,
    enable_per_monitor_dpi_awareness,
};
use frame_scene::{AppSettings, scan_wallpaper_library};
#[cfg(any(windows, target_os = "linux"))]
use frame_scene::{WallpaperProject, WallpaperType};

#[cfg(windows)]
use crate::install_ctrlc_flag;
use crate::parse_str_flag;
#[cfg(any(windows, target_os = "linux"))]
use crate::{cmd_run_video, has_flag, live2d, parse_opt_u64_flag, phase3, phase4b};

/// `frame-tools list-library [--extra-dir <path>] [--type scene|video|web|application]`
pub(crate) fn cmd_list_library(args: &[String]) -> Result<(), String> {
    let settings = AppSettings::load_or_default(&AppSettings::default_path())?;
    let mut extra_dirs = settings.extra_library_dirs.clone();
    if let Some(extra) = parse_str_flag(args, "--extra-dir") {
        extra_dirs.push(PathBuf::from(extra));
    }
    let we_override = parse_str_flag(args, "--we-assets")
        .map(PathBuf::from)
        .or(settings.we_assets_override);
    let type_filter = parse_str_flag(args, "--type").map(str::to_ascii_lowercase);

    let scan = scan_wallpaper_library(&extra_dirs, we_override.as_deref());

    let mut counts: HashMap<&str, usize> = HashMap::new();
    let filtered: Vec<_> = scan
        .entries
        .iter()
        .filter(|e| match type_filter.as_deref() {
            Some(f) => e.type_label().eq_ignore_ascii_case(f),
            None => true,
        })
        .collect();
    for e in &filtered {
        *counts.entry(e.type_label()).or_insert(0) += 1;
    }

    println!("=== frame-rust Wallpaper Library ===");
    println!("Scanned roots ({}):", scan.scanned_roots.len());
    for root in &scan.scanned_roots {
        println!("  - {}", root.display());
    }
    println!(
        "Wallpapers: {} total (Scene={}, Video={}, Web={}, Application={})",
        filtered.len(),
        counts.get("Scene").copied().unwrap_or(0),
        counts.get("Video").copied().unwrap_or(0),
        counts.get("Web").copied().unwrap_or(0),
        counts.get("Application").copied().unwrap_or(0),
    );
    println!();
    println!(
        "{:<14} {:<11} {:<10} {:<6} {:<5} {:<5} Title",
        "ID", "Type", "Source", "Audio", "Media", "Prev"
    );
    println!("{}", "-".repeat(86));
    for e in &filtered {
        println!(
            "{:<14} {:<11} {:<10} {:<6} {:<5} {:<5} {}",
            truncate_str(&e.id, 14),
            truncate_str(e.type_label(), 11),
            e.source.label(),
            if e.project.general.supportsaudioprocessing {
                "yes"
            } else {
                "-"
            },
            if e.project.general.supportsmultimedia {
                "yes"
            } else {
                "-"
            },
            if e.preview_path.is_some() { "yes" } else { "-" },
            e.title
        );
    }
    if !scan.warnings.is_empty() {
        println!("\nWarnings ({}):", scan.warnings.len());
        for w in &scan.warnings {
            println!("  [warn] {w}");
        }
    }
    Ok(())
}

/// `frame-tools show-config [--config <path>]`
pub(crate) fn cmd_show_config(args: &[String]) -> Result<(), String> {
    let path = parse_str_flag(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(AppSettings::default_path);
    let exists = path.is_file();
    let settings = AppSettings::load_or_default(&path)?;
    let pretty = settings.to_pretty_json()?;
    println!("Config path: {} (exists={exists})", path.display());
    println!("{pretty}");
    Ok(())
}

/// `frame-tools run-app <app-dir-or-exe> [--seconds N] [--synthetic] [--no-pause] [--no-tray]`
#[cfg(windows)]
pub(crate) fn cmd_run_app(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            "Usage: frame-tools run-app <app-dir-or-exe> [--seconds N] [--synthetic] [--no-pause] [--no-tray]"
                .to_string()
        })?;

    let (exe_path, working_dir, title) = resolve_app_input(&input)?;
    let max_seconds = parse_opt_u64_flag(args, "--seconds");
    let synthetic = has_flag(args, "--synthetic");
    let no_pause = has_flag(args, "--no-pause") || synthetic;
    let no_tray = has_flag(args, "--no-tray") || synthetic;

    let dpi_status = enable_per_monitor_dpi_awareness();
    let stop_flag = install_ctrlc_flag()?;

    let saved_settings =
        AppSettings::load_or_default(&AppSettings::default_path()).unwrap_or_default();
    let pause_policy = if no_pause {
        PausePolicy::disabled()
    } else {
        crate::build_pause_policy(&saved_settings, FullscreenPauseScope::PerMonitor)
    };

    let mut host = DesktopHost::new(DesktopHostConfig {
        composition_hint: SurfaceCompositionHint::LayeredChild,
        pause_policy,
        enable_raw_mouse_input: false,
        synthetic_host: synthetic,
        target_monitor: parse_str_flag(args, "--monitor").map(str::to_string),
        ..DesktopHostConfig::default()
    })
    .map_err(|e| e.to_string())?;

    let first_win = host
        .windows()
        .first()
        .ok_or_else(|| "no monitor windows created by DesktopHost".to_string())?;
    let monitor_dev = first_win.monitor().device_name.clone();

    let mut app_cfg = AppWallpaperConfig::new(exe_path.clone());
    app_cfg.working_dir = Some(working_dir);
    let mut embedded =
        EmbeddedAppWallpaper::launch_into(first_win, &app_cfg).map_err(|e| e.to_string())?;

    let mut tray = if !no_tray {
        SystemTrayIcon::new(&format!("frame-rust — {title}")).ok()
    } else {
        None
    };

    println!("=== frame-rust Phase 5 Application Wallpaper Runner ===");
    println!("Title        : {title}");
    println!("Executable   : {}", exe_path.display());
    println!(
        "Child PID    : {} (HWND=0x{:X})",
        embedded.pid(),
        embedded.child_hwnd_isize()
    );
    println!("DPI          : {dpi_status:?}");
    println!("Host Mode    : {:?}", host.embed_target().mode);
    println!("Monitor      : {monitor_dev}");
    println!("System Tray  : {}", tray.is_some());
    println!("Press Ctrl-C or right-click the tray icon -> Exit to stop cleanly.");

    let ready_event = parse_str_flag(args, "--ready-event");
    if let Some(ev) = ready_event {
        frame_desktop_host::signal_named_event(ev);
    }
    frame_desktop_host::lower_process_priority_below_normal();
    frame_desktop_host::trim_process_working_set();

    let start = Instant::now();
    let pause_poll_interval = Duration::from_millis(500);
    let mut last_pause_check = Instant::now();
    let mut manual_paused = false;
    let mut was_paused = false;

    while !stop_flag.load(Ordering::Acquire) {
        if let Some(limit) = max_seconds
            && start.elapsed() >= Duration::from_secs(limit)
        {
            break;
        }

        if let Some(ref mut t) = tray {
            for cmd in t.poll_commands() {
                match cmd {
                    TrayCommand::OpenUi
                    | TrayCommand::NextWallpaper
                    | TrayCommand::NextPlaylist => {}
                    TrayCommand::TogglePause => {
                        manual_paused = !manual_paused;
                        t.update_status(
                            manual_paused,
                            false,
                            &format!(
                                "frame-rust — {title}{}",
                                if manual_paused { " (Paused)" } else { "" }
                            ),
                        );
                    }
                    TrayCommand::ToggleMute => {}
                    TrayCommand::Reload => {
                        println!("Reloading application wallpaper...");
                        drop(embedded);
                        let win = host
                            .windows()
                            .first()
                            .ok_or_else(|| "monitor window unavailable on reload".to_string())?;
                        embedded = EmbeddedAppWallpaper::launch_into(win, &app_cfg)
                            .map_err(|e| e.to_string())?;
                    }
                    TrayCommand::Exit => {
                        stop_flag.store(true, Ordering::Release);
                    }
                }
            }
        }

        let check_pause = last_pause_check.elapsed() >= pause_poll_interval;
        if check_pause {
            last_pause_check = Instant::now();
        }
        let ev = host.poll_events(check_pause).map_err(|e| e.to_string())?;
        if ev.quit_requested {
            break;
        }
        // Explorer took the application's window down with the wallpaper window: start it again.
        if host.windows().iter().any(|w| !w.is_alive()) {
            host.wait_for_events(500);
            continue;
        }
        if ev.explorer_reattached
            && !embedded.is_alive()
            && let Some(win) = host.windows().first()
        {
            drop(embedded);
            embedded =
                EmbeddedAppWallpaper::launch_into(win, &app_cfg).map_err(|e| e.to_string())?;
        }
        if !embedded.is_alive() {
            println!("Embedded application exited on its own.");
            break;
        }
        if !ev.topology_diff.is_empty()
            && let Some(win) = host
                .windows()
                .iter()
                .find(|w| w.monitor().device_name == monitor_dev)
                .or_else(|| host.windows().first())
        {
            embedded.resize(win.monitor().bounds.width(), win.monitor().bounds.height());
        }

        let auto_paused = ev
            .pause_states
            .get(&monitor_dev)
            .is_some_and(|r| r.is_paused());
        let is_paused = manual_paused || auto_paused;
        embedded.set_paused(is_paused);
        if is_paused && !was_paused {
            was_paused = true;
            frame_desktop_host::trim_process_working_set();
        } else if !is_paused {
            was_paused = false;
        }

        host.wait_for_events(500);
    }

    // Strict drop order: terminate embedded app & remove tray icon BEFORE destroying host HWNDs.
    drop(embedded);
    drop(tray);
    drop(host);
    println!(
        "Clean application wallpaper shutdown complete ({:.2}s).",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

#[cfg(target_os = "linux")]
use crate::linux::saved_monitor_usable;

/// Windows targets the monitor saved in the settings as it is.
#[cfg(windows)]
fn saved_monitor_usable(_name: &str) -> bool {
    true
}

/// Whether the user chose all displays, so the default display must not narrow the wallpaper: the
/// manager says so with `--all-displays`, and a run from the settings alone (`restoring`) brings
/// back an all-displays wallpaper as it was.
#[cfg(any(windows, target_os = "linux"))]
fn wants_all_displays(flag_args: &[String], settings: &AppSettings, restoring: bool) -> bool {
    has_flag(flag_args, "--all-displays")
        || (restoring
            && settings.monitors.contains_key("default")
            && !settings
                .monitors
                .contains_key(settings.resolved_default_monitor()))
}

/// `frame-tools run-wallpaper [id-or-title-or-path] [--fps N] [--volume 0..100] [--mute] [--save] [--no-tray] [--seconds N]`
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn cmd_run_wallpaper(args: &[String]) -> Result<(), String> {
    let config_path = parse_str_flag(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(AppSettings::default_path);
    let mut settings = AppSettings::load_or_default(&config_path)?;

    let query = args.first().filter(|a| !a.starts_with("--")).cloned();
    let flag_args: &[String] = if query.is_some() { &args[1..] } else { args };

    let default_mon = settings.resolved_default_monitor().to_string();
    let explicit_mon = parse_str_flag(flag_args, "--monitor").map(str::to_string);
    let restoring = query.is_none() && explicit_mon.is_none();
    let all_displays = wants_all_displays(flag_args, &settings, restoring);
    let effective_mon = explicit_mon.clone().unwrap_or_else(|| {
        if all_displays {
            "default".to_string()
        } else {
            default_mon.clone()
        }
    });

    let resolved_path = match query {
        Some(q) => resolve_wallpaper_query(&q, &settings)?,
        None => settings
            .assignment_for_monitor(&effective_mon)
            .or_else(|| settings.monitors.values().next())
            .map(|a| a.wallpaper_path.clone())
            .ok_or_else(|| {
                "No wallpaper specified and no saved wallpaper in settings.json.\n\
                 Run `frame-tools list-library` or pass a Workshop ID / folder path (e.g. `frame-tools run-wallpaper 3085606089 --save`)."
                    .to_string()
            })?,
    };

    // If the resolved directory is a Wallpaper Engine preset (`"type": "preset"` or `"dependency"`
    // + `"preset": { ... }`), follow it to the target wallpaper directory while keeping the preset
    // directory so its property overrides are applied on top of the base wallpaper.
    let (resolved_path, wp_type, preset_dir) = resolve_preset_and_type(&resolved_path, &settings)?;

    // Merge CLI flags over persistent settings.
    let fps = parse_opt_u64_flag(flag_args, "--fps")
        .map(|v| v.clamp(1, 240) as u32)
        .unwrap_or(settings.target_fps);
    let volume = parse_opt_u64_flag(flag_args, "--volume")
        .map(|v| v.min(100) as u8)
        .unwrap_or(settings.master_volume);
    let muted = if has_flag(flag_args, "--mute") {
        true
    } else if has_flag(flag_args, "--unmute") {
        false
    } else {
        settings.muted
    };
    let high_perf = has_flag(flag_args, "--high-perf") || settings.high_perf_gpu;
    frame_video::set_high_performance(high_perf);
    // SAFETY: a worker runs one command and has started no thread yet.
    #[cfg(target_os = "linux")]
    unsafe {
        crate::linux::leave_nvidia_asleep(high_perf);
    }

    if has_flag(flag_args, "--save") {
        settings.target_fps = fps;
        settings.master_volume = volume;
        settings.muted = muted;
        settings.high_perf_gpu = high_perf;
        settings.set_monitor_wallpaper(effective_mon.clone(), resolved_path.clone());
        settings.save(&config_path)?;
        println!(
            "Saved wallpaper assignment `{}` to `{}`.",
            resolved_path.display(),
            config_path.display()
        );
    }

    // Build forwarded argument list for the specialized runner.
    let display_ov = settings.display_override_for_path(&resolved_path);
    let mut fwd = vec![resolved_path.to_string_lossy().into_owned()];
    if explicit_mon.is_none()
        && !all_displays
        && !has_flag(flag_args, "--span")
        && settings.display_mode != "span"
        && default_mon != "default"
        && saved_monitor_usable(&default_mon)
    {
        fwd.push("--monitor".into());
        fwd.push(default_mon.clone());
    }
    match wp_type {
        WallpaperType::Scene => {
            fwd.push("--fps".into());
            fwd.push(fps.to_string());
            fwd.push("--volume".into());
            fwd.push(volume.to_string());
            fwd.push("--speed".into());
            fwd.push(format!("{:.2}", display_ov.playback_speed));
            if muted {
                fwd.push("--mute".into());
            }
            if high_perf {
                fwd.push("--high-perf".into());
            }
            if let Some(we) = parse_str_flag(flag_args, "--we-assets")
                .map(str::to_string)
                .or_else(|| {
                    settings
                        .we_assets_override
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                })
            {
                fwd.push("--we-assets".into());
                fwd.push(we);
            }
            if let Some(ref pdir) = preset_dir {
                fwd.push("--preset-dir".into());
                fwd.push(pdir.to_string_lossy().into_owned());
            }
            if let Some(pres) = parse_str_flag(flag_args, "--presentation") {
                fwd.push("--presentation".into());
                fwd.push(pres.to_string());
            }
            if let Some(be) = parse_str_flag(flag_args, "--backend") {
                fwd.push("--backend".into());
                fwd.push(be.to_string());
            }
            forward_common_flags(flag_args, &mut fwd);
            phase4b::cmd_run_scene(&fwd)
        }
        WallpaperType::Video => {
            fwd.push("--volume".into());
            fwd.push(volume.to_string());
            fwd.push("--scale".into());
            fwd.push(display_ov.alignment.clone());
            fwd.push("--speed".into());
            fwd.push(format!("{:.2}", display_ov.playback_speed));
            if !muted && volume > 0 {
                fwd.push("--unmute".into());
            }
            if high_perf {
                fwd.push("--high-perf".into());
            }
            forward_common_flags(flag_args, &mut fwd);
            if frame_scene::is_stream_wallpaper_dir(&resolved_path) {
                crate::stream::cmd_run_stream(&fwd)
            } else {
                cmd_run_video(&fwd)
            }
        }
        WallpaperType::Web => {
            fwd.push("--fps".into());
            fwd.push(fps.to_string());
            if muted || volume == 0 {
                fwd.push("--mute".into());
            }
            if let Some(ref pdir) = preset_dir {
                fwd.push("--preset-dir".into());
                fwd.push(pdir.to_string_lossy().into_owned());
            }
            #[cfg(target_os = "linux")]
            fwd.push(
                if has_flag(flag_args, "--no-interactive")
                    || (!has_flag(flag_args, "--interactive") && !settings.allow_web_pointer_input)
                {
                    "--no-interactive".into()
                } else {
                    "--interactive".into()
                },
            );
            forward_common_flags(flag_args, &mut fwd);
            run_web(&fwd)
        }
        WallpaperType::Application => {
            forward_common_flags(flag_args, &mut fwd);
            run_application(&fwd)
        }
        WallpaperType::Live2D => {
            fwd.push("--fps".into());
            fwd.push(fps.to_string());
            fwd.push("--speed".into());
            fwd.push(format!("{:.2}", display_ov.playback_speed));
            if high_perf {
                fwd.push("--high-perf".into());
            }
            if let Some(pres) = parse_str_flag(flag_args, "--presentation") {
                fwd.push("--presentation".into());
                fwd.push(pres.to_string());
            }
            if let Some(be) = parse_str_flag(flag_args, "--backend") {
                fwd.push("--backend".into());
                fwd.push(be.to_string());
            }
            forward_common_flags(flag_args, &mut fwd);
            live2d::cmd_run_live2d(&fwd)
        }
        WallpaperType::Music => {
            let mut music_args = Vec::new();
            music_args.push("--fps".into());
            music_args.push(fps.to_string());
            if explicit_mon.is_none()
                && !has_flag(flag_args, "--span")
                && settings.display_mode != "span"
                && default_mon != "default"
            {
                music_args.push("--monitor".into());
                music_args.push(default_mon);
            }
            if high_perf {
                music_args.push("--high-perf".into());
            }
            music_args.push("--source".into());
            music_args.push(
                parse_str_flag(flag_args, "--source")
                    .unwrap_or(&settings.music.source_filter)
                    .to_string(),
            );
            let viz_on = if has_flag(flag_args, "--no-visualizer") {
                false
            } else if has_flag(flag_args, "--visualizer") {
                true
            } else {
                settings.music.visualizer_enabled
            };
            music_args.push(if viz_on {
                "--visualizer".into()
            } else {
                "--no-visualizer".into()
            });
            music_args.push("--viz-style".into());
            music_args.push(
                parse_str_flag(flag_args, "--viz-style")
                    .unwrap_or(&settings.music.visualizer_style)
                    .to_string(),
            );
            music_args.push("--backdrop".into());
            music_args.push(
                parse_str_flag(flag_args, "--backdrop")
                    .unwrap_or(&settings.music.backdrop_style)
                    .to_string(),
            );
            let art_on = if has_flag(flag_args, "--no-art") {
                false
            } else if has_flag(flag_args, "--art") {
                true
            } else {
                settings.music.show_album_art
            };
            if !art_on {
                music_args.push("--no-art".into());
            }
            let info_on = if has_flag(flag_args, "--no-info") {
                false
            } else if has_flag(flag_args, "--info") {
                true
            } else {
                settings.music.show_track_info
            };
            if !info_on {
                music_args.push("--no-info".into());
            }
            let prog_on = if has_flag(flag_args, "--no-progress") {
                false
            } else if has_flag(flag_args, "--progress") {
                true
            } else {
                settings.music.show_progress
            };
            if !prog_on {
                music_args.push("--no-progress".into());
            }
            let excl_browsers = if has_flag(flag_args, "--exclude-browsers") {
                true
            } else if has_flag(flag_args, "--include-browsers") {
                false
            } else {
                settings.music.exclude_browsers
            };
            if excl_browsers {
                music_args.push("--exclude-browsers".into());
            }
            let ctrl_on = if has_flag(flag_args, "--no-controls") {
                false
            } else if has_flag(flag_args, "--controls") {
                true
            } else {
                settings.music.show_controls
            };
            if !ctrl_on {
                music_args.push("--no-controls".into());
            }
            if let Some(pres) = parse_str_flag(flag_args, "--presentation") {
                music_args.push("--presentation".into());
                music_args.push(pres.to_string());
            }
            if let Some(be) = parse_str_flag(flag_args, "--backend") {
                music_args.push("--backend".into());
                music_args.push(be.to_string());
            }
            forward_common_flags(flag_args, &mut music_args);
            crate::music::cmd_run_music(&music_args)
        }
        other => Err(format!(
            "unsupported wallpaper type `{other:?}` for `{}`",
            resolved_path.display()
        )),
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn run_web(args: &[String]) -> Result<(), String> {
    phase3::cmd_run_web(args)
}

#[cfg(windows)]
fn run_application(args: &[String]) -> Result<(), String> {
    cmd_run_app(args)
}

#[cfg(target_os = "linux")]
fn run_application(_args: &[String]) -> Result<(), String> {
    Err(crate::linux::APP_UNSUPPORTED.to_string())
}

#[cfg(any(windows, target_os = "linux"))]
fn forward_common_flags(src: &[String], dst: &mut Vec<String>) {
    if let Some(secs) = parse_opt_u64_flag(src, "--seconds") {
        dst.push("--seconds".into());
        dst.push(secs.to_string());
    }
    if let Some(mon) = parse_str_flag(src, "--monitor") {
        dst.push("--monitor".into());
        dst.push(mon.to_string());
    }
    if let Some(ev) = parse_str_flag(src, "--ready-event") {
        dst.push("--ready-event".into());
        dst.push(ev.to_string());
    }
    for flag in ["--music", "--music-volume", crate::transition::FADE_FROM] {
        if let Some(value) = parse_str_flag(src, flag) {
            dst.push(flag.into());
            dst.push(value.to_string());
        }
    }
    for flag in [
        "--synthetic",
        "--no-pause",
        "--no-tray",
        "--devtools",
        "--span",
    ] {
        if has_flag(src, flag) {
            dst.push(flag.into());
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn resolve_wallpaper_query(query: &str, settings: &AppSettings) -> Result<PathBuf, String> {
    let direct = PathBuf::from(query);
    if direct.exists() {
        return Ok(direct);
    }
    let scan = scan_wallpaper_library(
        &settings.extra_library_dirs,
        settings.we_assets_override.as_deref(),
    );
    if let Some(entry) = scan.find_by_id_or_title(query) {
        return Ok(entry.dir.clone());
    }
    Err(format!(
        "wallpaper `{query}` not found on disk or in library (scanned {} wallpapers across {} root(s))",
        scan.entries.len(),
        scan.scanned_roots.len()
    ))
}

#[cfg(any(windows, target_os = "linux"))]
fn resolve_preset_and_type(
    path: &Path,
    settings: &AppSettings,
) -> Result<(PathBuf, WallpaperType, Option<PathBuf>), String> {
    let ty = detect_wallpaper_type(path)?;
    if ty != WallpaperType::Preset || !path.is_dir() {
        return Ok((path.to_path_buf(), ty, None));
    }
    if let Ok(proj) = WallpaperProject::load_from_dir(path) {
        let target_hint = proj
            .preset_target()
            .or_else(|| (!proj.file.trim().is_empty()).then_some(proj.file.as_str()));
        if let Some(hint) = target_hint {
            let trimmed = hint.trim();
            let direct = PathBuf::from(trimmed);
            if direct.exists() {
                let target_dir = if direct.is_file() {
                    direct.parent().unwrap_or(&direct).to_path_buf()
                } else {
                    direct
                };
                if let Ok(t) = detect_wallpaper_type(&target_dir)
                    && t != WallpaperType::Preset
                {
                    return Ok((target_dir, t, Some(path.to_path_buf())));
                }
            }
            // Try matching a workshop ID or relative sibling directory inside workshop/431960.
            let candidate_id = Path::new(trimmed)
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or(trimmed);
            if let Ok(resolved) = resolve_wallpaper_query(candidate_id, settings)
                && resolved != path
                && let Ok(t) = detect_wallpaper_type(&resolved)
                && t != WallpaperType::Preset
            {
                return Ok((resolved, t, Some(path.to_path_buf())));
            }
        }
    }
    // Fallback: inspect files directly inside the preset directory itself.
    if let Some(inferred) = WallpaperProject::load_or_infer_from_dir(path) {
        let inferred_ty = inferred.wallpaper_type();
        if !matches!(inferred_ty, WallpaperType::Preset | WallpaperType::Other(_)) {
            return Ok((path.to_path_buf(), inferred_ty, None));
        }
    }
    Err(format!(
        "preset wallpaper `{}` references a base wallpaper that is not installed locally",
        path.display()
    ))
}

#[cfg(any(windows, target_os = "linux"))]
fn detect_wallpaper_type(path: &Path) -> Result<WallpaperType, String> {
    if frame_scene::is_music_wallpaper_dir(path) {
        return Ok(WallpaperType::Music);
    }
    if path.is_dir() {
        if let Some(proj) = WallpaperProject::load_or_infer_from_dir(path) {
            let ty = proj.wallpaper_type();
            if !matches!(ty, WallpaperType::Other(_)) {
                return Ok(ty);
            }
        }
        return Err(format!(
            "cannot detect wallpaper type in directory `{}` (no scene/web/video/application files found)",
            path.display()
        ));
    }
    if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".model3.json"))
    {
        return Ok(WallpaperType::Live2D);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "pkg" | "json" => Ok(WallpaperType::Scene),
        "gif" | "png" | "jpg" | "jpeg" | "webp" | "bmp" => Ok(WallpaperType::Video),
        e if frame_scene::VIDEO_EXTENSIONS.contains(&e) => Ok(WallpaperType::Video),
        "html" | "htm" => Ok(WallpaperType::Web),
        "exe" => Ok(WallpaperType::Application),
        _ => Err(format!(
            "cannot infer wallpaper type from file extension `{}`",
            path.display()
        )),
    }
}

#[cfg(windows)]
fn resolve_app_input(input: &Path) -> Result<(PathBuf, PathBuf, String), String> {
    if input.is_dir() {
        let proj = WallpaperProject::load_from_dir(input).map_err(|e| e.to_string())?;
        if !proj.raw_type.is_empty() && proj.wallpaper_type() != WallpaperType::Application {
            return Err(format!(
                "`{}` has project type `{}` (expected `application`)",
                input.display(),
                proj.raw_type
            ));
        }
        let exe = proj.resolve_entry_path(input).map_err(|e| e.to_string())?;
        let title = if proj.title.trim().is_empty() {
            exe.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Application")
                .to_string()
        } else {
            proj.title
        };
        Ok((exe, input.to_path_buf(), title))
    } else {
        let wd = input
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let title = input
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("Application")
            .to_string();
        Ok((input.to_path_buf(), wd, title))
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn the_default_display_does_not_narrow_a_choice_of_all_displays() {
        let mut settings = AppSettings {
            default_monitor: "DP-1".to_string(),
            ..AppSettings::default()
        };
        let flag = ["--all-displays".to_string()];
        assert!(wants_all_displays(&flag, &settings, false));
        // Nothing chosen: the default display decides.
        assert!(!wants_all_displays(&[], &settings, false));
        assert!(!wants_all_displays(&[], &settings, true));
        settings.set_monitor_wallpaper("default", PathBuf::from("a"));
        assert!(wants_all_displays(&[], &settings, true));
        // A wallpaper named on the command line goes to the default display.
        assert!(!wants_all_displays(&[], &settings, false));
        settings.set_monitor_wallpaper("DP-1", PathBuf::from("b"));
        assert!(!wants_all_displays(&[], &settings, true));
    }

    #[cfg(windows)]
    #[test]
    fn detects_direct_music_json_file_as_music_not_scene() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("frame_rust_phase5_music_{unique}"));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = dir.join(frame_scene::MUSIC_MANIFEST_FILE);
        std::fs::write(&manifest, r#"{"kind":"now_playing"}"#).unwrap();
        assert_eq!(detect_wallpaper_type(&manifest), Ok(WallpaperType::Music));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
