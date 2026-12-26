//! Native low-power Now Playing / Music wallpaper CLI runner (`run-music`).
//!
//! Follows Spotify, Apple Music, or any active media session (Windows SMTC, MPRIS on Linux) with
//! its album art and an optional loopback FFT: no web view and no video decoding. When the
//! visualizer is disabled, audio capture is never even started. On Linux album art may be
//! downloaded from the `https` URL the player names, and the on-desktop buttons are not shown,
//! as wallpaper windows get no clicks there.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use frame_audio::{
    MediaSourceFilter, MediaTransportCommand, SmtcMediaMonitor, WasapiLoopbackCapture,
};
use frame_desktop_host::{
    DesktopHost, DesktopHostConfig, FullscreenPauseScope, PausePolicy, SurfaceCompositionHint,
    SystemTrayIcon, TrayCommand, enable_per_monitor_dpi_awareness, trim_process_working_set,
};
use frame_render::{
    GpuContext, GpuContextConfig, GpuPowerProfile, GraphicsBackendPreference, MusicBackdropStyle,
    MusicControlButton, MusicRenderConfig, MusicRenderer, MusicVisualizerStyle, RenderError,
    SceneMonitorSurface, SurfaceAcquireFailure,
};
use frame_scene::{AppSettings, MusicWallpaperConfig};

use crate::present_stall::PresentStalls;
use crate::{has_flag, install_ctrlc_flag, parse_opt_u64_flag, parse_str_flag};

/// Displays that did not get the newest frame, because they were paused or could not take it.
/// Without a visualizer nothing else would draw them once the change is over, and they would
/// keep showing the previous track.
#[derive(Debug, Default)]
struct OutdatedDisplays(HashSet<String>);

impl OutdatedDisplays {
    /// Records whether the display `name` got the current frame.
    fn record(&mut self, name: &str, drawn: bool) {
        if drawn {
            self.0.remove(name);
        } else {
            self.0.insert(name.to_string());
        }
    }

    /// Whether one of the `displays` that is not paused has to be drawn.
    fn due<'a>(
        &self,
        mut displays: impl Iterator<Item = &'a str>,
        is_paused: impl Fn(&str) -> bool,
    ) -> bool {
        displays.any(|name| self.0.contains(name) && !is_paused(name))
    }
}

struct MusicRenderBundle {
    // Drop surfaces & renderer before gpu!
    surfaces: HashMap<String, SceneMonitorSurface>,
    renderer: MusicRenderer,
    gpu: GpuContext,
}

impl MusicRenderBundle {
    fn build(
        host: &DesktopHost,
        gpu_cfg: GpuContextConfig,
        render_cfg: MusicRenderConfig,
        music: &MusicWallpaperConfig,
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

        let mut renderer = MusicRenderer::new(&gpu, target_format, render_cfg);
        let screen_side = host
            .windows()
            .iter()
            .map(|w| w.monitor().bounds.width().max(w.monitor().bounds.height()))
            .max()
            .unwrap_or(1920);
        if let Err(err) = renderer.load_background(&gpu, music, screen_side) {
            tracing::warn!("Falling back to the built-in Music background: {err}");
        }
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
        self.surfaces.retain(|k, _| active.contains_key(k.as_str()));
        for win in host.windows() {
            let dev = &win.monitor().device_name;
            let mw = win.monitor().bounds.width().max(1);
            let mh = win.monitor().bounds.height().max(1);
            if let Some(ms) = self.surfaces.get_mut(dev) {
                ms.resize(&self.gpu, mw, mh);
            } else {
                // SAFETY: `surfaces` are dropped before `host`.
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

fn resolve_music_config(
    args: &[String],
    saved: &MusicWallpaperConfig,
) -> (MediaSourceFilter, bool, MusicRenderConfig) {
    let source_filter = parse_str_flag(args, "--source")
        .map(MediaSourceFilter::parse)
        .unwrap_or_else(|| MediaSourceFilter::parse(&saved.source_filter));

    let exclude_browsers = if has_flag(args, "--exclude-browsers") {
        true
    } else if has_flag(args, "--include-browsers") {
        false
    } else {
        saved.exclude_browsers
    };

    let visualizer_enabled = if has_flag(args, "--no-visualizer") {
        false
    } else if has_flag(args, "--visualizer") {
        true
    } else {
        saved.visualizer_enabled
    };

    let visualizer_style = parse_str_flag(args, "--viz-style")
        .map(MusicVisualizerStyle::parse)
        .unwrap_or_else(|| MusicVisualizerStyle::parse(&saved.visualizer_style));

    let backdrop = parse_str_flag(args, "--backdrop")
        .map(MusicBackdropStyle::parse)
        .unwrap_or_else(|| MusicBackdropStyle::parse(&saved.backdrop_style));

    let show_album_art = if has_flag(args, "--no-art") {
        false
    } else if has_flag(args, "--art") {
        true
    } else {
        saved.show_album_art
    };

    let show_track_info = if has_flag(args, "--no-info") {
        false
    } else if has_flag(args, "--info") {
        true
    } else {
        saved.show_track_info
    };

    let show_progress = if has_flag(args, "--no-progress") {
        false
    } else if has_flag(args, "--progress") {
        true
    } else {
        saved.show_progress
    };

    // Buttons that cannot be clicked are not drawn.
    let show_controls = if cfg!(target_os = "linux") || has_flag(args, "--no-controls") {
        false
    } else if has_flag(args, "--controls") {
        true
    } else {
        saved.show_controls
    };

    (
        source_filter,
        exclude_browsers,
        MusicRenderConfig {
            backdrop,
            visualizer_enabled,
            visualizer_style,
            show_album_art,
            show_track_info,
            show_progress,
            show_controls,
        },
    )
}

/// Runs the native low-power Now Playing / Music wallpaper behind desktop icons.
pub(crate) fn cmd_run_music(args: &[String]) -> Result<(), String> {
    let dpi_status = enable_per_monitor_dpi_awareness();
    let settings = AppSettings::load_or_default(&AppSettings::default_path()).unwrap_or_default();
    let (source_filter, exclude_browsers, render_cfg) = resolve_music_config(args, &settings.music);

    let fps = parse_opt_u64_flag(args, "--fps")
        .map(|v| v.clamp(1, 240) as u32)
        .unwrap_or(settings.target_fps)
        .clamp(1, 120);
    let max_seconds = parse_opt_u64_flag(args, "--seconds");
    let synthetic = has_flag(args, "--synthetic");
    let no_tray = has_flag(args, "--no-tray") || synthetic;
    let no_pause = has_flag(args, "--no-pause") || synthetic;
    let high_perf = has_flag(args, "--high-perf") || settings.high_perf_gpu;
    let stop_flag = install_ctrlc_flag()?;
    // SAFETY: a worker runs one command and has started no thread yet (the handler above waits).
    #[cfg(target_os = "linux")]
    unsafe {
        crate::linux::leave_nvidia_asleep(high_perf);
    }

    let pause_policy = if no_pause {
        PausePolicy::disabled()
    } else {
        let scope = match parse_str_flag(args, "--pause-mode").unwrap_or("per-monitor") {
            "all" => FullscreenPauseScope::AllMonitors,
            _ => FullscreenPauseScope::PerMonitor,
        };
        crate::build_pause_policy(&settings, scope)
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
        enable_raw_mouse_input: render_cfg.show_controls && !synthetic,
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
        allow_software_fallback: cfg!(target_os = "linux"),
    };

    let mut bundle_opt = Some(MusicRenderBundle::build(
        &host,
        gpu_cfg,
        render_cfg,
        &settings.music,
    )?);
    let mut smtc_monitor = SmtcMediaMonitor::start_with_options(
        source_filter,
        render_cfg.show_album_art
            || matches!(
                render_cfg.backdrop,
                MusicBackdropStyle::Blur | MusicBackdropStyle::Gradient
            ),
        exclude_browsers,
    );
    // Do not start WASAPI loopback capture at all when the visualizer is disabled.
    let mut audio_capture = render_cfg
        .visualizer_enabled
        .then(WasapiLoopbackCapture::start);
    let mut media_rev = 0u64;
    let mut timeline_rev = 0u64;

    let mut tray = if !no_tray {
        SystemTrayIcon::new("frame-rust — Now Playing").ok()
    } else {
        None
    };

    println!("=== frame-rust Native Music Wallpaper Runner ===");
    println!("Source       : {}", source_filter.label());
    println!(
        "Options      : visualizer={} ({:?}), backdrop={:?}, art={}, info={}, progress={}, controls={}",
        render_cfg.visualizer_enabled,
        render_cfg.visualizer_style,
        render_cfg.backdrop,
        render_cfg.show_album_art,
        render_cfg.show_track_info,
        render_cfg.show_progress,
        render_cfg.show_controls
    );
    println!("DPI          : {dpi_status:?}");
    println!("Host Mode    : {:?}", host.embed_target().mode);
    if let Some(ref bundle) = bundle_opt {
        println!(
            "GPU          : {} ({:?})",
            bundle.gpu.summary().name,
            bundle.gpu.summary().backend
        );
    }
    println!("Target FPS   : {fps} | Monitors: {}", host.windows().len());

    // Sync initial snapshot before revealing so frame 1 already displays current track/artwork.
    if let Some(ref mut bundle) = bundle_opt {
        if let Some(snap) = smtc_monitor.snapshot_if_changed(&mut media_rev) {
            bundle.renderer.update_media(&bundle.gpu, snap);
        } else {
            bundle
                .renderer
                .update_media(&bundle.gpu, smtc_monitor.latest());
        }
    }

    let ready_event = parse_str_flag(args, "--ready-event");
    let mut ready_signaled = false;
    frame_desktop_host::lower_process_priority_below_normal();

    let active_frame_period = Duration::from_secs_f64(1.0 / f64::from(fps));
    let progress_idle_period = Duration::from_secs(1);
    let pause_poll_interval = Duration::from_millis(500);
    let mut last_pause_check = Instant::now() - pause_poll_interval;
    let mut last_draw = Instant::now() - Duration::from_secs(10);
    let mut next_frame = Instant::now();
    let start = Instant::now();
    let mut manual_paused = false;
    let mut was_all_paused = false;
    let mut windows_revealed = false;
    let mut rendered_frames: u64 = 0;
    // Linux: monitors owed a frame even while paused, and recovery of stalled windows.
    let mut unpainted = crate::unpainted_monitors(&host);
    let mut stalls = PresentStalls::default();
    let mut outdated = OutdatedDisplays::default();
    // Drain any pre-existing latched mouse clicks before entering the event loop.
    let _ = host.take_raw_left_button_events();
    let (mut prev_lbutton_down, _) = host.poll_left_mouse_button();

    while !stop_flag.load(Ordering::Acquire) {
        transition.tick();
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
                        | TrayCommand::NextPlaylist
                        | TrayCommand::ToggleMute => {}
                        TrayCommand::TogglePause => {
                            manual_paused = !manual_paused;
                            t.update_status(
                                manual_paused,
                                false,
                                if manual_paused {
                                    "frame-rust — Now Playing (Paused)"
                                } else {
                                    "frame-rust — Now Playing"
                                },
                            );
                        }
                        TrayCommand::Reload => {
                            // Drop old surfaces BEFORE creating new swapchains on the same HWND.
                            drop(bundle_opt.take());
                            let mut fresh = MusicRenderBundle::build(
                                &host,
                                gpu_cfg,
                                render_cfg,
                                &settings.music,
                            )?;
                            fresh
                                .renderer
                                .update_media(&fresh.gpu, smtc_monitor.latest());
                            bundle_opt = Some(fresh);
                            media_rev = 0;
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
            if !ev.topology_diff.is_empty()
                && let Some(ref mut bundle) = bundle_opt
            {
                for lost in &ev.topology_diff.removed {
                    bundle.surfaces.remove(lost);
                }
                bundle.sync_with_host(&host)?;
                bundle
                    .renderer
                    .update_media(&bundle.gpu, smtc_monitor.latest());
                unpainted = crate::unpainted_monitors(&host);
                crate::owe_new_windows_a_frame(&mut unpainted, &ev.topology_diff);
            }

            let all_paused = manual_paused
                || (!ev.pause_states.is_empty() && ev.pause_states.values().all(|r| r.is_paused()));
            if all_paused && windows_revealed && unpainted.is_empty() {
                if !was_all_paused {
                    was_all_paused = true;
                    if let Some(ref audio) = audio_capture {
                        audio.set_paused(true);
                    }
                    if let Some(ref bundle) = bundle_opt {
                        bundle.gpu.wait_idle();
                    }
                    trim_process_working_set();
                }
                host.wait_for_events(500);
                next_frame = Instant::now();
                continue;
            }
            if was_all_paused {
                was_all_paused = false;
                if let Some(ref audio) = audio_capture {
                    audio.set_paused(false);
                }
                // Discard mouse clicks made inside fullscreen games/apps while paused.
                let _ = host.take_raw_left_button_events();
                let (down, _) = host.poll_left_mouse_button();
                prev_lbutton_down = down;
            }

            let Some(ref mut bundle) = bundle_opt else {
                break None;
            };

            // Pull SMTC updates with lock-free revision gating (single lock/clone per update).
            if let Some(snap) = smtc_monitor.snapshot_if_changed(&mut media_rev) {
                bundle.renderer.update_media(&bundle.gpu, snap);
                let _ = smtc_monitor.timeline_if_changed(&mut timeline_rev);
            } else if smtc_monitor
                .timeline_if_changed(&mut timeline_rev)
                .is_some()
            {
                let latest = smtc_monitor.latest();
                bundle.renderer.update_media(&bundle.gpu, latest);
            }

            if let Some(ref audio) = audio_capture {
                bundle.renderer.update_spectrum(audio.snapshot());
            }

            // Lightweight desktop transport button hover & click hit-testing (zero extra threads).
            if render_cfg.show_controls {
                let (raw_downs, _) = host.take_raw_left_button_events();
                let (lbutton_down, lbutton_pressed) = host.poll_left_mouse_button();
                let clicked = raw_downs > 0
                    || (lbutton_down && !prev_lbutton_down)
                    || (!prev_lbutton_down && lbutton_pressed);
                prev_lbutton_down = lbutton_down;

                let mut hovered = None;
                let cursor_info = host
                    .sample_cursor_now()
                    .filter(|c| {
                        c.over_desktop
                            && (!cfg!(target_os = "linux")
                                || !ev
                                    .pause_states
                                    .get(&c.monitor_device)
                                    .is_some_and(|r| r.is_paused()))
                    })
                    .map(|c| (c.monitor_device.clone(), c.local_px));
                if let Some((mon_dev, local_px)) = cursor_info
                    && let Some(win) = host
                        .windows()
                        .iter()
                        .find(|w| w.monitor().device_name == mon_dev)
                {
                    hovered = bundle.renderer.hit_test_control(
                        win.monitor().bounds.width(),
                        win.monitor().bounds.height(),
                        local_px.0 as f32,
                        local_px.1 as f32,
                    );
                }
                bundle.renderer.set_hovered_control(hovered);
                if clicked && let Some(btn) = hovered {
                    let cmd = match btn {
                        MusicControlButton::Previous => MediaTransportCommand::Previous,
                        MusicControlButton::PlayPause => MediaTransportCommand::PlayPause,
                        MusicControlButton::Next => MediaTransportCommand::Next,
                    };
                    smtc_monitor.send_transport(cmd);
                }
            }

            let now = Instant::now();
            let needs_immediate = !windows_revealed || bundle.renderer.take_needs_redraw();
            let continuous = bundle.renderer.needs_continuous_redraw();
            let due_progress = bundle.renderer.is_playing()
                && render_cfg.show_progress
                && last_draw.elapsed() >= progress_idle_period;

            let owed = !unpainted.is_empty()
                || outdated.due(
                    host.windows()
                        .iter()
                        .map(|w| w.monitor().device_name.as_str()),
                    |dev| ev.pause_states.get(dev).is_some_and(|r| r.is_paused()),
                );
            if needs_immediate || due_progress || ((continuous || owed) && now >= next_frame) {
                break Some(ev);
            }

            // Sleep cleanly to keep idle GPU at ~0% when paused, stopped, or visualizer is off.
            if continuous {
                let left = next_frame.saturating_duration_since(now);
                host.wait_for_frame(
                    left.clamp(Duration::from_millis(1), Duration::from_millis(100)),
                );
            } else {
                host.wait_for_events(if bundle.renderer.is_playing() {
                    250
                } else {
                    350
                });
            }
        };

        let Some(ev) = ev else {
            break;
        };

        let now = Instant::now();
        next_frame = (next_frame + active_frame_period).max(now);
        last_draw = now;
        let time_sec = start.elapsed().as_secs_f32();

        let mut need_rebuild = false;
        if let Some(ref mut bundle) = bundle_opt {
            // Advance physics & ease-outs exactly once per frame across all monitors.
            bundle.renderer.step_simulation();
            for win in host.windows() {
                let dev = &win.monitor().device_name;
                if windows_revealed
                    && ev.pause_states.get(dev).is_some_and(|r| r.is_paused())
                    && !unpainted.contains(dev)
                {
                    outdated.record(dev, false);
                    continue;
                }
                if let Some(ms) = bundle.surfaces.get(dev) {
                    let outcome =
                        ms.render_music_frame(&bundle.gpu, &mut bundle.renderer, time_sec);
                    stalls.observe(dev, &outcome);
                    match outcome {
                        Ok(()) => {
                            rendered_frames += 1;
                            unpainted.remove(dev);
                            outdated.record(dev, true);
                        }
                        Err(RenderError::SurfaceAcquire(SurfaceAcquireFailure::Lost)) => {
                            need_rebuild = true;
                            break;
                        }
                        Err(RenderError::SurfaceAcquire(
                            SurfaceAcquireFailure::Timeout | SurfaceAcquireFailure::Outdated,
                        )) => {
                            // Asking again is what makes `stalls` replace a stalled Linux window.
                            if cfg!(target_os = "linux") {
                                outdated.record(dev, false);
                            }
                        }
                        Err(err) => return Err(err.to_string()),
                    }
                }
            }
        }
        if let Some(ref mut bundle) = bundle_opt
            && stalls.recover(&mut host, |dev| {
                bundle.surfaces.remove(dev);
            })?
        {
            bundle.sync_with_host(&host)?;
            unpainted = crate::unpainted_monitors(&host);
        }
        if !windows_revealed {
            host.reveal_windows();
            windows_revealed = true;
        }
        // Linux windows map with their first frame, so the ready event waits for it.
        if !ready_signaled && (rendered_frames > 0 || cfg!(windows)) {
            ready_signaled = true;
            if let Some(ev_name) = ready_event {
                frame_desktop_host::signal_named_event(ev_name);
                transition.begin();
            }
        }
        if need_rebuild && !host.windows().is_empty() {
            // Drop old surfaces BEFORE creating new swapchains on the same HWND.
            drop(bundle_opt.take());
            let mut fresh = MusicRenderBundle::build(&host, gpu_cfg, render_cfg, &settings.music)?;
            fresh
                .renderer
                .update_media(&fresh.gpu, smtc_monitor.latest());
            bundle_opt = Some(fresh);
            unpainted = crate::unpainted_monitors(&host);
        }
    }

    if let Some(ref mut audio) = audio_capture {
        audio.stop();
    }
    smtc_monitor.stop();
    drop(bundle_opt);
    drop(tray);
    drop(host);
    println!(
        "Clean music wallpaper shutdown complete: rendered_frames={rendered_frames}, elapsed={:.2}s",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::OutdatedDisplays;

    #[test]
    fn a_display_that_missed_a_frame_is_drawn_once_it_is_no_longer_paused() {
        let displays = || ["a", "b"].into_iter();
        let mut outdated = OutdatedDisplays::default();
        assert!(!outdated.due(displays(), |_| false));
        outdated.record("a", false);
        outdated.record("b", true);
        assert!(!outdated.due(displays(), |name| name == "a"));
        assert!(outdated.due(displays(), |_| false));
        // An unplugged display must not keep the others drawing.
        assert!(!outdated.due(["b"].into_iter(), |_| false));
        outdated.record("a", true);
        assert!(!outdated.due(displays(), |_| false));
    }
}
