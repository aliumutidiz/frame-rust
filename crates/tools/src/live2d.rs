//! Native Live2D Cubism wallpaper CLI runners (`run-live2d` and `render-live2d`).

#[cfg(any(windows, target_os = "linux"))]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(any(windows, target_os = "linux"))]
use std::sync::atomic::Ordering;
#[cfg(any(windows, target_os = "linux"))]
use std::time::Duration;
use std::time::Instant;

#[cfg(any(windows, target_os = "linux"))]
use frame_desktop_host::{
    DesktopHost, DesktopHostConfig, FullscreenPauseScope, PausePolicy, SurfaceCompositionHint,
    SystemTrayIcon, TrayCommand, enable_per_monitor_dpi_awareness, trim_process_working_set,
};
use frame_render::{
    Dx12PresentationMode, GpuContext, GpuContextConfig, GpuPowerProfile, Live2DRenderer,
    parse_live2d_bg_color,
};
#[cfg(any(windows, target_os = "linux"))]
use frame_render::{
    GraphicsBackendPreference, RenderError, SceneAlignment, SceneMonitorSurface,
    SurfaceAcquireFailure,
};
use frame_scene::{AppSettings, WallpaperProject};

#[cfg(any(windows, target_os = "linux"))]
use crate::present_stall::PresentStalls;
#[cfg(any(windows, target_os = "linux"))]
use crate::{has_flag, install_ctrlc_flag, parse_opt_u64_flag};
use crate::{parse_str_flag, parse_u64_flag};

/// Resolves a `.model3.json` file path from either a direct file path or a wallpaper directory.
fn resolve_model3_path(input: &Path) -> Result<(PathBuf, Option<WallpaperProject>), String> {
    if input.is_file() {
        let project = input
            .parent()
            .and_then(|dir| WallpaperProject::load_from_dir(dir).ok());
        return Ok((input.to_path_buf(), project));
    }
    if input.is_dir() {
        if let Ok(proj) = WallpaperProject::load_from_dir(input)
            && !proj.file.trim().is_empty()
            && let Ok(entry) = proj.resolve_entry_path(input)
            && entry.is_file()
        {
            return Ok((entry, Some(proj)));
        }
        if let Ok(entries) = std::fs::read_dir(input) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".model3.json"))
                {
                    return Ok((p, None));
                }
            }
        }
    }
    Err(format!(
        "No `.model3.json` Live2D model found at `{}`",
        input.display()
    ))
}

fn resolve_clear_color(
    input: &Path,
    project: Option<&WallpaperProject>,
    settings: &AppSettings,
) -> [f32; 3] {
    let overrides = settings.property_overrides_for_path(input);
    if let Some(val) = overrides
        .get("schemecolor")
        .or_else(|| overrides.get("backgroundcolor"))
        .and_then(|v| v.as_str())
        && let Some(rgb) = parse_live2d_bg_color(val)
    {
        return rgb;
    }
    if let Some(proj) = project
        && let Some(prop) = proj
            .all_properties()
            .get("schemecolor")
            .or_else(|| proj.all_properties().get("backgroundcolor"))
        && let Some(raw) = prop.value.as_str()
        && let Some(rgb) = parse_live2d_bg_color(raw)
    {
        return rgb;
    }
    [0.09, 0.11, 0.14]
}

fn resolve_bg_image(
    input: &Path,
    project: Option<&WallpaperProject>,
    settings: &AppSettings,
) -> Option<PathBuf> {
    let overrides = settings.property_overrides_for_path(input);
    let raw = overrides
        .get("backgroundimage")
        .and_then(|v| v.as_str())
        .or_else(|| {
            project
                .and_then(|p| p.all_properties().get("backgroundimage"))
                .and_then(|pr| pr.value.as_str())
        })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    if p.is_file() {
        return Some(p);
    }
    let rel = if input.is_dir() {
        input.join(trimmed)
    } else {
        input.parent().map(|d| d.join(trimmed)).unwrap_or(p)
    };
    rel.is_file().then_some(rel)
}

/// `frame-tools render-live2d <model3-or-dir> --out <out.png> [--width 1920] [--height 1080] [--time 0.0]`
pub(crate) fn cmd_render_live2d(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            "Usage: frame-tools render-live2d <model3-or-dir> --out <out.png> [--width 1920] [--height 1080] [--time 0.0]"
                .to_string()
        })?;
    let out_path = parse_str_flag(args, "--out")
        .map(PathBuf::from)
        .ok_or_else(|| "Missing required `--out <path.png>` argument".to_string())?;
    let width = parse_u64_flag(args, "--width", 1920).clamp(64, 7680) as u32;
    let height = parse_u64_flag(args, "--height", 1080).clamp(64, 4320) as u32;
    let time_sec: f32 = parse_str_flag(args, "--time")
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(0.0);

    let (model3_path, project) = resolve_model3_path(&input)?;
    let settings = AppSettings::load_or_default(&AppSettings::default_path()).unwrap_or_default();
    let clear_color = resolve_clear_color(&input, project.as_ref(), &settings);
    let bg_image = resolve_bg_image(&input, project.as_ref(), &settings);

    let gpu_cfg = GpuContextConfig {
        #[cfg(windows)]
        backend: GraphicsBackendPreference::Dx12,
        #[cfg(not(windows))]
        backend: GpuContextConfig::default().backend,
        power_profile: GpuPowerProfile::LowPower,
        dx12_presentation: Dx12PresentationMode::HwndSwapchain,
        allow_software_fallback: true,
    };
    let instance = GpuContext::create_instance(gpu_cfg);
    let gpu = GpuContext::new(instance, None, gpu_cfg).map_err(|e| e.to_string())?;

    let t0 = Instant::now();
    let mut renderer =
        Live2DRenderer::load_offscreen(&gpu, &model3_path, clear_color, bg_image.as_deref())
            .map_err(|e| e.to_string())?;
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

    if time_sec > 0.0 {
        let steps = ((time_sec / (1.0 / 60.0)).ceil() as usize).clamp(1, 600);
        let step_dt = time_sec / steps as f32;
        for _ in 0..steps {
            renderer.step(step_dt);
        }
    }

    let t1 = Instant::now();
    renderer
        .render_to_png(&gpu, width, height, &out_path)
        .map_err(|e| e.to_string())?;
    let render_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let r = renderer.report();
    println!("=== frame-rust Offscreen Live2D Render ===");
    println!("Model      : {}", r.model_path.display());
    #[cfg(target_os = "linux")]
    println!(
        "GPU        : {} ({:?}, {:?})",
        gpu.summary().name,
        gpu.summary().backend,
        gpu.summary().device_type
    );
    println!("Output     : {} ({width}x{height})", out_path.display());
    println!(
        "Model Info : drawables={}, textures={}, idle_motions={}, tap_motions={}, physics={}, hit_areas={}",
        r.drawable_count,
        r.texture_count,
        r.idle_motion_count,
        r.tap_motion_count,
        r.has_physics,
        r.hit_area_count
    );
    println!("Timing     : load={load_ms:.1} ms, render+save={render_ms:.1} ms");
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
struct Live2DRenderBundle {
    // Drop surfaces & renderer before gpu!
    surfaces: HashMap<String, SceneMonitorSurface>,
    renderer: Live2DRenderer,
    gpu: GpuContext,
}

#[cfg(any(windows, target_os = "linux"))]
impl Live2DRenderBundle {
    fn build(
        host: &DesktopHost,
        gpu_cfg: GpuContextConfig,
        model3_path: &Path,
        clear_color: [f32; 3],
        bg_image: Option<&Path>,
        alignment: SceneAlignment,
    ) -> Result<Self, String> {
        let instance = GpuContext::create_instance(gpu_cfg);
        let first_win = host
            .windows()
            .first()
            .ok_or_else(|| "no monitor windows created by DesktopHost".to_string())?;

        // SAFETY: `surfaces` are always dropped before `DesktopHost` drops windows.
        let first_surface = unsafe { GpuContext::create_surface_for_window(&instance, first_win) }
            .map_err(|e| e.to_string())?;
        let gpu =
            GpuContext::new(instance, Some(&first_surface), gpu_cfg).map_err(|e| e.to_string())?;

        let mut surfaces = HashMap::new();
        let first_dev = first_win.monitor().device_name.clone();
        let first_ms = SceneMonitorSurface::new(
            &gpu,
            first_surface,
            first_win.monitor().bounds.width(),
            first_win.monitor().bounds.height(),
        )
        .map_err(|e| e.to_string())?;
        let target_format = first_ms.format();
        surfaces.insert(first_dev, first_ms);

        for win in host.windows().iter().skip(1) {
            let dev = win.monitor().device_name.clone();
            let mw = win.monitor().bounds.width().max(1);
            let mh = win.monitor().bounds.height().max(1);
            // SAFETY: `surfaces` are always dropped before `DesktopHost` drops windows.
            let surf = unsafe { GpuContext::create_surface_for_window(gpu.instance(), win) }
                .map_err(|e| e.to_string())?;
            let ms = SceneMonitorSurface::new(&gpu, surf, mw, mh).map_err(|e| e.to_string())?;
            surfaces.insert(dev, ms);
        }

        let mut renderer =
            Live2DRenderer::load(&gpu, model3_path, target_format, clear_color, bg_image)
                .map_err(|e| e.to_string())?;
        renderer.set_alignment(alignment);
        trim_process_working_set();

        Ok(Self {
            surfaces,
            renderer,
            gpu,
        })
    }

    fn sync_with_host(&mut self, host: &DesktopHost) -> Result<(), String> {
        let active: HashMap<&str, (u32, u32)> = host
            .windows()
            .iter()
            .map(|w| {
                (
                    w.monitor().device_name.as_str(),
                    (
                        w.monitor().bounds.width().max(1),
                        w.monitor().bounds.height().max(1),
                    ),
                )
            })
            .collect();
        self.surfaces
            .retain(|dev, _| active.contains_key(dev.as_str()));

        for win in host.windows() {
            let dev = &win.monitor().device_name;
            let mw = win.monitor().bounds.width().max(1);
            let mh = win.monitor().bounds.height().max(1);
            if let Some(existing) = self.surfaces.get_mut(dev) {
                existing.resize(&self.gpu, mw, mh);
            } else {
                // SAFETY: `surfaces` are always dropped before `DesktopHost` drops windows.
                let surf =
                    unsafe { GpuContext::create_surface_for_window(self.gpu.instance(), win) }
                        .map_err(|e| e.to_string())?;
                let ms =
                    SceneMonitorSurface::new(&self.gpu, surf, mw, mh).map_err(|e| e.to_string())?;
                self.surfaces.insert(dev.clone(), ms);
            }
        }
        Ok(())
    }
}

/// `frame-tools run-live2d <model3-or-dir> [--fps 30] [--seconds N] [--high-perf] [--no-pause] [--no-tray]`
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn cmd_run_live2d(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            "Usage: frame-tools run-live2d <model3-or-dir> [--fps 30] [--seconds N] [--high-perf] [--no-pause] [--no-tray]"
                .to_string()
        })?;

    let (model3_path, project) = resolve_model3_path(&input)?;
    let fps = parse_u64_flag(args, "--fps", 30).clamp(1, 240) as u32;
    let speed: f32 = parse_str_flag(args, "--speed")
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(1.0)
        .clamp(0.25, 2.0);
    let max_seconds = parse_opt_u64_flag(args, "--seconds");
    let synthetic = has_flag(args, "--synthetic");
    let no_pause = has_flag(args, "--no-pause") || synthetic;
    let no_tray = has_flag(args, "--no-tray") || synthetic;
    let high_perf = has_flag(args, "--high-perf");

    let saved_settings =
        AppSettings::load_or_default(&AppSettings::default_path()).unwrap_or_default();
    let clear_color = resolve_clear_color(&input, project.as_ref(), &saved_settings);
    let bg_image = resolve_bg_image(&input, project.as_ref(), &saved_settings);
    // Live2D characters default to `Contain` (full character framed, never zoomed 1.78×)
    // unless the user explicitly selects another alignment override.
    let alignment = saved_settings
        .explicit_display_override_for_path(&input)
        .map(|disp| SceneAlignment::parse(&disp.alignment))
        .unwrap_or(SceneAlignment::Contain);

    let dpi_status = enable_per_monitor_dpi_awareness();
    let stop_flag = install_ctrlc_flag()?;

    let pause_policy = if no_pause {
        PausePolicy::disabled()
    } else {
        crate::build_pause_policy(&saved_settings, FullscreenPauseScope::PerMonitor)
    };

    let presentation_flag = parse_str_flag(args, "--presentation");
    let backend_flag = parse_str_flag(args, "--backend");
    let backend = crate::phase4b::resolve_graphics_backend(backend_flag)?;
    let explicit_hwnd_or_vulkan = matches!(
        presentation_flag.map(str::to_ascii_lowercase).as_deref(),
        Some("hwnd")
    ) || backend == GraphicsBackendPreference::Vulkan;
    let composition_hint = if explicit_hwnd_or_vulkan {
        SurfaceCompositionHint::LayeredChild
    } else {
        SurfaceCompositionHint::DirectCompositionChild
    };

    let mut host = DesktopHost::new(DesktopHostConfig {
        composition_hint,
        pause_policy,
        enable_raw_mouse_input: true,
        synthetic_host: synthetic,
        target_monitor: parse_str_flag(args, "--monitor").map(str::to_string),
        span_all_monitors: has_flag(args, "--span"),
        start_hidden: true,
    })
    .map_err(|e| crate::host_error(e, parse_str_flag(args, "--monitor")))?;
    let mut transition = crate::transition::Transition::show(args, &host);
    let dx12_presentation =
        crate::phase4b::resolve_dx12_presentation(presentation_flag, host.embed_target().mode)?;

    let gpu_cfg = GpuContextConfig {
        backend,
        power_profile: if high_perf {
            GpuPowerProfile::HighPerformance
        } else {
            GpuPowerProfile::LowPower
        },
        dx12_presentation,
        allow_software_fallback: false,
    };

    let mut bundle = Live2DRenderBundle::build(
        &host,
        gpu_cfg,
        &model3_path,
        clear_color,
        bg_image.as_deref(),
        alignment,
    )?;
    let title = project
        .as_ref()
        .map(|p| p.title.trim())
        .filter(|t| !t.is_empty())
        .unwrap_or("Live2D");
    let mut tray = if !no_tray {
        SystemTrayIcon::new(&format!("frame-rust — {title}")).ok()
    } else {
        None
    };

    let rep = bundle.renderer.report();
    println!("=== frame-rust Native Live2D Runner ===");
    println!("Model        : {}", rep.model_path.display());
    println!("DPI          : {dpi_status:?}");
    println!("Host Mode    : {:?}", host.embed_target().mode);
    #[cfg(windows)]
    let presentation = format!("{:?}", bundle.gpu.summary().dx12_presentation);
    #[cfg(target_os = "linux")]
    let presentation = "Wayland";
    println!(
        "GPU          : {} ({:?}, present={}, format={:?})",
        bundle.gpu.summary().name,
        bundle.gpu.summary().backend,
        presentation,
        bundle
            .surfaces
            .values()
            .next()
            .map(SceneMonitorSurface::format)
    );
    println!(
        "Model Stats  : drawables={}, textures={}, idle={}, tap={}, physics={}, hit_areas={}",
        rep.drawable_count,
        rep.texture_count,
        rep.idle_motion_count,
        rep.tap_motion_count,
        rep.has_physics,
        rep.hit_area_count
    );
    println!("Target FPS   : {fps} | Monitors: {}", host.windows().len());

    let ready_event = parse_str_flag(args, "--ready-event");
    // On Linux the event is sent from the loop, once the first frame is on screen.
    #[cfg(target_os = "linux")]
    let mut pending_ready = ready_event;
    #[cfg(windows)]
    if let Some(ev) = ready_event {
        frame_desktop_host::signal_named_event(ev);
        transition.begin();
    }
    frame_desktop_host::lower_process_priority_below_normal();

    let frame_period = Duration::from_secs_f64(1.0 / f64::from(fps));
    let pause_poll_interval = Duration::from_millis(500);
    let mut last_pause_check = Instant::now() - pause_poll_interval;
    let mut last_step = Instant::now();
    let mut next_frame = Instant::now();
    let start = Instant::now();
    let mut manual_paused = false;
    let mut was_all_paused = false;
    let mut windows_revealed = false;
    let mut unpainted = crate::unpainted_monitors(&host);
    let mut stalls = PresentStalls::default();
    let mut rendered_frames: u64 = 0;
    let mut prev_lbutton_down = false;

    while !stop_flag.load(Ordering::Acquire) {
        transition.tick();
        // Drift-free frame pacing loop: wait cleanly until `next_frame` even when raw mouse
        // input wakes `MsgWaitForMultipleObjectsEx`, avoiding irregular micro-stutter frames.
        let ev = loop {
            if stop_flag.load(Ordering::Acquire) {
                break None;
            }
            if let Some(limit) = max_seconds
                && start.elapsed() >= Duration::from_secs(limit)
            {
                break None;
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
                            bundle = Live2DRenderBundle::build(
                                &host,
                                gpu_cfg,
                                &model3_path,
                                clear_color,
                                bg_image.as_deref(),
                                alignment,
                            )?;
                            unpainted = crate::unpainted_monitors(&host);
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
                break None;
            }
            if !ev.topology_diff.is_empty() {
                for lost in &ev.topology_diff.removed {
                    bundle.surfaces.remove(lost);
                }
                bundle.sync_with_host(&host)?;
                unpainted = crate::unpainted_monitors(&host);
                crate::owe_new_windows_a_frame(&mut unpainted, &ev.topology_diff);
            }

            let all_paused = manual_paused
                || (!ev.pause_states.is_empty() && ev.pause_states.values().all(|r| r.is_paused()));
            // Paint 1 initial frame before pausing so the desktop is never blank on maximized start.
            if all_paused && windows_revealed && unpainted.is_empty() {
                #[cfg(target_os = "linux")]
                {
                    let _ = host.take_raw_left_button_events();
                    prev_lbutton_down = host.poll_left_mouse_button().0;
                }
                if !was_all_paused {
                    was_all_paused = true;
                    bundle.gpu.wait_idle();
                    trim_process_working_set();
                }
                last_step = Instant::now();
                host.wait_for_events(500);
                next_frame = Instant::now();
                continue;
            }
            was_all_paused = false;

            let now = Instant::now();
            if now >= next_frame || !windows_revealed {
                break Some(ev);
            }
            host.wait_for_frame((next_frame - now).min(Duration::from_millis(250)));
        };

        let Some(ev) = ev else {
            break;
        };

        let now = Instant::now();
        next_frame = (next_frame + frame_period).max(now);

        // Feed smooth cursor tracking & click hit-area triggers (borrow without cloning).
        let (raw_downs, _raw_ups) = host.take_raw_left_button_events();
        let (lbutton_down, lbutton_pressed) = host.poll_left_mouse_button();
        if let Some(cur) = host.sample_cursor_now() {
            bundle
                .renderer
                .set_mouse_norm(cur.normalized_xy.0, cur.normalized_xy.1);
            if cur.over_desktop
                && (!cfg!(target_os = "linux")
                    || !ev
                        .pause_states
                        .get(&cur.monitor_device)
                        .is_some_and(|r| r.is_paused()))
            {
                let triggered_down = raw_downs > 0
                    || (lbutton_down && !prev_lbutton_down)
                    || (!prev_lbutton_down && lbutton_pressed);
                if triggered_down {
                    bundle
                        .renderer
                        .dispatch_cursor_down(cur.normalized_xy.0, cur.normalized_xy.1);
                }
            }
        }
        prev_lbutton_down = lbutton_down;

        let dt = now.duration_since(last_step).as_secs_f32() * speed;
        last_step = now;
        bundle.renderer.step(dt);

        let mut need_rebuild = false;
        for win in host.windows() {
            let dev = &win.monitor().device_name;
            if windows_revealed
                && ev.pause_states.get(dev).is_some_and(|r| r.is_paused())
                && !unpainted.contains(dev)
            {
                continue;
            }
            if let Some(ms) = bundle.surfaces.get(dev) {
                let outcome = ms.render_live2d_frame(&bundle.gpu, &mut bundle.renderer);
                stalls.observe(dev, &outcome);
                match outcome {
                    Ok(()) => {
                        rendered_frames += 1;
                        unpainted.remove(dev);
                    }
                    Err(RenderError::SurfaceAcquire(SurfaceAcquireFailure::Lost)) => {
                        need_rebuild = true;
                        break;
                    }
                    Err(RenderError::SurfaceAcquire(
                        SurfaceAcquireFailure::Timeout | SurfaceAcquireFailure::Outdated,
                    )) => {}
                    Err(err) => return Err(err.to_string()),
                }
            }
        }
        if stalls.recover(&mut host, |dev| {
            bundle.surfaces.remove(dev);
        })? {
            bundle.sync_with_host(&host)?;
            unpainted = crate::unpainted_monitors(&host);
        }
        if !windows_revealed {
            host.reveal_windows();
            windows_revealed = true;
        }
        #[cfg(target_os = "linux")]
        if rendered_frames > 0
            && let Some(ev) = pending_ready.take()
        {
            frame_desktop_host::signal_named_event(ev);
            transition.begin();
        }
        if need_rebuild {
            bundle = Live2DRenderBundle::build(
                &host,
                gpu_cfg,
                &model3_path,
                clear_color,
                bg_image.as_deref(),
                alignment,
            )?;
            unpainted = crate::unpainted_monitors(&host);
        }
    }

    drop(bundle);
    drop(tray);
    drop(host);
    println!(
        "Clean Live2D shutdown complete: rendered_frames={rendered_frames}, elapsed={:.2}s",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}
