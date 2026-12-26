//! Phase 4b CLI subcommands:
//! - `render-scene`: deterministic off-screen PNG rendering of Wallpaper Engine scenes.
//! - `compare`: quantitative visual parity diff (PSNR, SSIM, p99 error, amplified diff PNG).
//! - `run-scene`: live multi-monitor behind-icons scene wallpaper runner.

#[cfg(any(windows, target_os = "linux"))]
use std::collections::HashMap;
#[cfg(any(windows, target_os = "linux"))]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(any(windows, target_os = "linux"))]
use std::sync::atomic::Ordering;
#[cfg(any(windows, target_os = "linux"))]
use std::sync::{Mutex, PoisonError};
#[cfg(any(windows, target_os = "linux"))]
use std::time::Duration;
use std::time::Instant;

use frame_audio::{
    AudioSpectrumSnapshot, MediaCover, MediaMetadataSnapshot,
    MediaPlaybackState as AudioMediaPlaybackState,
};
#[cfg(any(windows, target_os = "linux"))]
use frame_audio::{
    MediaSourceFilter, OtherAudioMonitor, SceneSoundPlayer, SmtcMediaMonitor, WasapiLoopbackCapture,
};
#[cfg(any(windows, target_os = "linux"))]
use frame_desktop_host::{
    DesktopHost, DesktopHostConfig, FullscreenPauseScope, PausePolicy, SurfaceCompositionHint,
    SystemTrayIcon, TrayCommand, enable_per_monitor_dpi_awareness, trim_process_working_set,
};
#[cfg(any(windows, target_os = "linux"))]
use frame_render::ScriptSoundOp;
#[cfg(any(windows, target_os = "linux"))]
use frame_render::context::ChosenAdapter;
#[cfg(windows)]
use frame_render::still_frame::{Picture, StillFrame};
use frame_render::{
    Dx12PresentationMode, GpuContext, GpuContextConfig, GpuPowerProfile, GraphicsBackendPreference,
    SceneAssetSource, SceneRenderer, compare_png_files,
};
#[cfg(any(windows, target_os = "linux"))]
use frame_render::{SceneAlignment, SceneMonitorSurface, SceneQualityConfig};

#[cfg(any(windows, target_os = "linux"))]
use crate::present_stall::PresentStalls;
use crate::{has_flag, parse_str_flag};
#[cfg(any(windows, target_os = "linux"))]
use crate::{install_ctrlc_flag, parse_opt_u64_flag, parse_u64_flag};

/// Linux monitor rectangles can overlap in physical coordinates under mixed scaling.
#[cfg(any(windows, target_os = "linux"))]
fn scene_cursor_key(cursor: &frame_desktop_host::CursorSnapshot) -> (&str, (i32, i32)) {
    let monitor = if cfg!(target_os = "linux") {
        cursor.monitor_device.as_str()
    } else {
        ""
    };
    (monitor, cursor.local_px)
}

/// Passes what SceneScript asked of sound layers on to the player.
#[cfg(any(windows, target_os = "linux"))]
fn apply_sound_ops(player: &mut SceneSoundPlayer, ops: Vec<ScriptSoundOp>) {
    for op in ops {
        match op {
            ScriptSoundOp::Play(name) => player.play(&name),
            ScriptSoundOp::Stop(name) => player.stop_layer(&name),
            ScriptSoundOp::Pause(name) => player.pause_layer(&name),
            ScriptSoundOp::Volume(name, volume) => player.set_layer_volume(&name, volume),
        }
    }
}

/// Follows what is playing, with its cover: scenes show it and take colors from it.
#[cfg(any(windows, target_os = "linux"))]
fn start_media_monitor() -> SmtcMediaMonitor {
    SmtcMediaMonitor::start_with_options(MediaSourceFilter::All, true, false)
}

/// Plays a scene from the start while the cursor follows `steps`, such as `1 0.5 0.5; 2 0.9 0.3 click`:
/// seconds, position on the screen and, optionally, `down`, `up` or `click`. Prints what the scene does.
fn play_pointer(
    renderer: &mut SceneRenderer,
    gpu: &GpuContext,
    size: (u32, u32),
    steps: &str,
    until_sec: f32,
) -> Result<Option<(f32, f32)>, String> {
    let mut pending = Vec::new();
    for step in steps.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let mut words = step.split_whitespace();
        let mut number = || words.next().and_then(|word| word.parse::<f32>().ok());
        let (Some(time), Some(x), Some(y)) = (number(), number(), number()) else {
            return Err(format!(
                "`{step}` is not `<seconds> <x> <y> [down|up|click]`"
            ));
        };
        pending.push((time, (x, y), words.next().unwrap_or("").to_string()));
    }
    let mut pending = pending.into_iter().peekable();
    let mut cursor = None;
    let mut places = renderer.layer_places();
    let mut shared = renderer.shared_values();
    let mut playing: HashMap<String, String> = HashMap::new();
    for sound in renderer.take_sound_ops() {
        println!("  load {sound:?}");
    }
    let mut frame = 0u32;
    loop {
        let time = frame as f32 / 30.0;
        while let Some((_, (x, y), action)) = pending.next_if(|(at, ..)| *at <= time) {
            cursor = Some((x, y));
            renderer.dispatch_cursor_move(x, y);
            println!(
                "{time:6.2} {action} ({x}, {y}) {:?}",
                renderer.layers_under(x, y)
            );
            if matches!(action.as_str(), "down" | "click") {
                renderer.dispatch_cursor_down(x, y);
            }
            if matches!(action.as_str(), "up" | "click") {
                renderer.dispatch_cursor_up(x, y);
            }
        }
        renderer.follow_cursor(cursor);
        renderer
            .render_to_rgba(gpu, size.0, size.1, time, cursor)
            .map_err(|e| e.to_string())?;
        for sound in renderer.take_sound_ops() {
            println!("{time:6.2} {sound:?}");
        }
        let now = renderer.shared_values();
        for (name, value) in &now {
            // Numbers can change in every frame.
            let as_number = |value: Option<&serde_json::Value>| value.and_then(|v| v.as_f64());
            let changed = match (as_number(Some(value)), as_number(shared.get(name))) {
                (Some(a), Some(b)) => a.trunc() != b.trunc(),
                _ => shared.get(name) != Some(value),
            };
            if changed {
                println!("{time:6.2} shared.{name} = {value}");
                shared.insert(name.clone(), value.clone());
            }
        }
        for (layer, clips) in renderer.active_clips(time) {
            let before = playing.entry(layer.to_string()).or_default();
            if frame.is_multiple_of(6) && *before != clips {
                println!("{time:6.2} {layer} plays [{clips}]");
                *before = clips;
            }
        }
        let now = renderer.layer_places();
        for ((layer, is_shown, [x, y, _]), before) in now.iter().zip(&mut places) {
            if *is_shown != before.1 {
                println!(
                    "{time:6.2} {} {layer}",
                    if *is_shown { "shows" } else { "hides" }
                );
                before.1 = *is_shown;
            }
            let moved = (x - before.2[0]).abs().max((y - before.2[1]).abs());
            if frame.is_multiple_of(15) && moved > 100.0 {
                println!("{time:6.2} moves {layer} to {x:.0}, {y:.0}");
                before.2 = [*x, *y, 0.0];
            }
        }
        if time >= until_sec {
            return Ok(cursor);
        }
        frame += 1;
    }
}

/// `frame-tools render-scene <scene-dir-or-pkg> --out <out.png> [--size WxH] [--time 0.0] [--we-assets <path>]`
pub(crate) fn cmd_render_scene(args: &[String]) -> Result<(), String> {
    let scene_path = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            "Usage: frame-tools render-scene <scene-dir-or-pkg> --out <out.png> [--size 1920x1080] [--time 0.0] [--we-assets <path>]".to_string()
        })?;

    let out_path = parse_str_flag(args, "--out")
        .map(PathBuf::from)
        .ok_or_else(|| "missing required `--out <out.png>` argument".to_string())?;
    let (width, height) = parse_size_flag(args, "--size").unwrap_or((1920, 1080));
    let time_sec = parse_str_flag(args, "--time")
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(0.0);
    let we_assets = parse_str_flag(args, "--we-assets").map(PathBuf::from);
    let preset_dir = parse_str_flag(args, "--preset-dir").map(PathBuf::from);
    let high_perf = has_flag(args, "--high-perf");
    let demo_audio = has_flag(args, "--demo-audio");
    let demo_media = has_flag(args, "--demo-media");
    let demo_click = has_flag(args, "--demo-click");
    let demo_pointer_move = has_flag(args, "--demo-pointer-move");
    let skip_text = has_flag(args, "--skip-text");
    let use_saved_props = has_flag(args, "--use-saved-props");

    let cfg = GpuContextConfig {
        #[cfg(windows)]
        backend: GraphicsBackendPreference::Dx12WithVulkanFallback,
        #[cfg(not(windows))]
        backend: GraphicsBackendPreference::Vulkan,
        dx12_presentation: Dx12PresentationMode::DirectCompositionVisual,
        power_profile: if high_perf {
            GpuPowerProfile::HighPerformance
        } else {
            GpuPowerProfile::LowPower
        },
        allow_software_fallback: true,
    };
    let instance = GpuContext::create_instance(cfg);
    let gpu = GpuContext::new(instance, None, cfg).map_err(|e| e.to_string())?;

    let mut assets =
        SceneAssetSource::open(&scene_path, we_assets.as_deref()).map_err(|e| e.to_string())?;
    if let Some(ref pdir) = preset_dir
        && let Ok(pproj) = frame_scene::WallpaperProject::load_from_dir(pdir)
    {
        let preset_ov = pproj.preset_overrides();
        if !preset_ov.is_empty() {
            assets = assets.with_user_property_overrides(preset_ov);
        }
    }
    let mut quality = SceneQualityConfig {
        skip_text,
        ..SceneQualityConfig::default()
    };
    if use_saved_props {
        let saved_settings =
            frame_scene::AppSettings::load_or_default(&frame_scene::AppSettings::default_path())
                .unwrap_or_default();
        let mut overrides = saved_settings.property_overrides_for_path(&scene_path);
        if let Some(ref pdir) = preset_dir {
            overrides.extend(saved_settings.property_overrides_for_path(pdir));
        }
        if !overrides.is_empty() {
            assets = assets.with_user_property_overrides(overrides);
        }
        let disp =
            saved_settings.display_override_for_path(preset_dir.as_deref().unwrap_or(&scene_path));
        quality.alignment = SceneAlignment::parse(&disp.alignment);
        quality.position = [disp.position_x, disp.position_y];
        quality.color = frame_render::ColorAdjustments::from_display_override(&disp);
    }
    let t0 = Instant::now();
    let mut renderer = SceneRenderer::load_offscreen_for_viewport_with_quality(
        &gpu,
        &assets,
        Some((width, height)),
        quality,
    )
    .map_err(|e| e.to_string())?;
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    if demo_audio {
        let mut snap = AudioSpectrumSnapshot::SILENT;
        for i in 0..64 {
            let x = i as f32 / 63.0;
            let wave = (0.85 * (-x * 1.4).exp() + 0.25 * (x * 14.0).sin().abs()).clamp(0.05, 1.0);
            snap.left_64[i] = wave;
            snap.right_64[i] = (wave * 0.92).clamp(0.05, 1.0);
            snap.peak = snap.peak.max(wave);
        }
        renderer.set_audio_spectrum(snap);
    }
    if demo_media {
        // Four squares, to tell how the cover is placed.
        let side = 128;
        let pixels = (0..side * side).flat_map(|i| match (i % side < 64, i / side < 64) {
            (true, true) => [230, 30, 60, 255],
            (false, true) => [20, 160, 230, 255],
            (true, false) => [240, 200, 40, 255],
            (false, false) => [40, 200, 120, 255],
        });
        let media = MediaMetadataSnapshot {
            title: "Bohemian Rhapsody - Remastered 2011".to_string(),
            artist: "Queen".to_string(),
            sub_title: String::new(),
            album_title: "A Night at the Opera".to_string(),
            album_artist: "Queen".to_string(),
            state: AudioMediaPlaybackState::Playing,
            position_sec: 42.0,
            duration_sec: 354.0,
            cover: MediaCover::from_rgba(side, side, pixels.collect()).map(Arc::new),
            ..Default::default()
        };
        renderer.dispatch_media(&gpu, &media);
        // Warm up fade-in scripts (e.g. `timerIn = 2.0s` + `fadeInDur = 0.5s`) before final capture.
        let mut t = 0.0f32;
        while t < time_sec {
            let _ = renderer.render_to_rgba(&gpu, 64, 64, t, None);
            t += 1.0 / 30.0;
        }
    }
    if demo_click {
        let _ = renderer.render_to_rgba(&gpu, 64, 64, 0.0, None);
        renderer.dispatch_cursor_down(0.5, 0.5);
        renderer.dispatch_cursor_up(0.5, 0.5);
        renderer.set_pointer_buttons(true, true);
        let mut t = 1.0 / 30.0;
        while t < time_sec {
            let _ = renderer.render_to_rgba(&gpu, 64, 64, t, Some((0.5, 0.5)));
            renderer.set_pointer_buttons(false, false);
            t += 1.0 / 30.0;
        }
    }
    let mut final_cursor = None;
    if let Some(steps) = parse_str_flag(args, "--pointer") {
        final_cursor = play_pointer(&mut renderer, &gpu, (width, height), steps, time_sec)?;
    }
    if demo_pointer_move {
        let steps = 18usize;
        let dt = 1.0 / 30.0;
        let start_t = (time_sec - (steps as f32) * dt).max(0.0);
        for i in 0..steps {
            let frac = i as f32 / (steps - 1) as f32;
            let cx = 0.35 + 0.30 * frac;
            let cy = 0.55;
            if i == steps / 2 {
                renderer.set_pointer_buttons(true, true);
            } else {
                renderer.set_pointer_buttons(false, false);
            }
            let _ = renderer.render_to_rgba(
                &gpu,
                width,
                height,
                start_t + i as f32 * dt,
                Some((cx, cy)),
            );
            final_cursor = Some((cx, cy));
        }
    }
    renderer.fit_effect_targets(&gpu, time_sec);
    renderer
        .render_to_png(&gpu, width, height, time_sec, final_cursor, &out_path)
        .map_err(|e| e.to_string())?;
    let render_ms = t1.elapsed().as_secs_f64() * 1000.0;

    let r = renderer.report();
    println!("=== Scene Render Complete ===");
    println!("Scene      : {}", scene_path.display());
    println!(
        "WE Assets  : {}",
        assets.we_assets_dir().map_or_else(
            || "(not found; using fallback shaders)".to_string(),
            |p| p.display().to_string()
        )
    );
    println!(
        "GPU        : {} ({:?}, BC={})",
        gpu.summary().name,
        gpu.summary().backend,
        gpu.supports_bc_compression()
    );
    #[cfg(target_os = "linux")]
    println!("GPU type   : {:?}", gpu.summary().device_type);
    println!("Ortho      : {}x{}", r.ortho_size.0, r.ortho_size.1);
    println!("Output     : {} ({width}x{height})", out_path.display());
    println!(
        "Layers     : rendered={}, skipped={}",
        r.rendered_layers,
        r.skipped_layers.len()
    );
    for skip in &r.skipped_layers {
        println!("  [skip] {skip}");
    }
    println!(
        "Textures   : bc_direct={}, uncompressed={}",
        r.bc_textures, r.uncompressed_textures
    );
    println!(
        "Shaders    : we_translated={}, fallback={}",
        r.we_shaders_compiled, r.fallback_shaders_used
    );
    println!(
        "Effects    : loaded={}, passes={}, skipped={}",
        r.effects_loaded,
        r.effect_passes_compiled,
        r.effects_skipped.len()
    );
    println!("Particles  : loaded={}", r.particles_loaded);
    println!(
        "Puppets    : loaded={}, models3d={}",
        r.puppets_loaded, r.models_3d_loaded
    );
    println!(
        "Text/Script: texts={}, scripts={}, uses_audio={}, uses_media={}",
        r.texts_loaded,
        r.scripts_loaded,
        renderer.uses_audio(),
        renderer.uses_media()
    );
    println!(
        "Audio/Light: sounds={}, lights={}",
        r.sounds_loaded, r.lights_loaded
    );
    for skip in &r.effects_skipped {
        println!("  [effect-skip] {skip}");
    }
    println!("Timing     : load={load_ms:.1} ms, render+save={render_ms:.1} ms");
    Ok(())
}

/// `frame-tools compare <ref.png> <cand.png> [--diff-out <diff.png>] [--min-ssim 0.98] [--min-psnr 30.0]`
pub(crate) fn cmd_compare(args: &[String]) -> Result<(), String> {
    let positionals: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    if positionals.len() < 2 {
        return Err(
            "Usage: frame-tools compare <ref.png> <cand.png> [--diff-out <diff.png>] [--min-ssim 0.98] [--min-psnr 30.0]"
                .to_string(),
        );
    }
    let ref_path = PathBuf::from(positionals[0]);
    let cand_path = PathBuf::from(positionals[1]);
    let diff_out = parse_str_flag(args, "--diff-out").map(PathBuf::from);
    let min_ssim = parse_str_flag(args, "--min-ssim").and_then(|s| s.parse::<f64>().ok());
    let min_psnr = parse_str_flag(args, "--min-psnr").and_then(|s| s.parse::<f64>().ok());

    let rep =
        compare_png_files(&ref_path, &cand_path, diff_out.as_deref()).map_err(|e| e.to_string())?;

    println!("=== Visual Parity Compare ===");
    println!("Reference  : {}", ref_path.display());
    println!("Candidate  : {}", cand_path.display());
    println!("Dimensions : {}x{}", rep.width, rep.height);
    println!("PSNR       : {:.2} dB", rep.psnr_db);
    println!("SSIM       : {:.6}", rep.ssim);
    println!("MAE / RMSE : {:.3} / {:.3} (0..255)", rep.mae, rep.rmse);
    println!(
        "p99 / Max  : {} / {} (per-channel 0..255)",
        rep.p99_channel_error, rep.max_channel_error
    );
    if let Some(out) = diff_out {
        println!("Diff PNG   : {}", out.display());
    }

    if let Some(thresh) = min_ssim
        && rep.ssim < thresh
    {
        return Err(format!("SSIM {:.6} below threshold {thresh:.6}", rep.ssim));
    }
    if let Some(thresh) = min_psnr
        && rep.psnr_db < thresh
    {
        return Err(format!(
            "PSNR {:.2} dB below threshold {thresh:.2} dB",
            rep.psnr_db
        ));
    }
    Ok(())
}

/// How often a paused wallpaper looks whether it can be seen again. Only measured on Windows, where
/// 100 ms costs 0.5% of one core.
#[cfg(any(windows, target_os = "linux"))]
const RESUME_POLL_MS: u32 = if cfg!(windows) { 100 } else { 500 };

/// What stays of a scene between loads: the adapter, some 5 MB.
#[cfg(any(windows, target_os = "linux"))]
fn kept_adapter() -> std::sync::MutexGuard<'static, Option<ChosenAdapter>> {
    static ADAPTER: Mutex<Option<ChosenAdapter>> = Mutex::new(None);
    ADAPTER.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(any(windows, target_os = "linux"))]
fn take_adapter() -> Option<ChosenAdapter> {
    kept_adapter().take()
}

#[cfg(any(windows, target_os = "linux"))]
struct SceneRenderBundle {
    // Field declaration order matters: drop surfaces & renderer before gpu!
    surfaces: HashMap<String, SceneMonitorSurface>,
    renderer: SceneRenderer,
    gpu: GpuContext,
}

#[cfg(any(windows, target_os = "linux"))]
impl SceneRenderBundle {
    fn build(
        host: &DesktopHost,
        gpu_cfg: GpuContextConfig,
        scene_path: &Path,
        we_assets: Option<&Path>,
        preset_dir: Option<&Path>,
    ) -> Result<Self, String> {
        let build =
            |chosen| Self::build_on(chosen, host, gpu_cfg, scene_path, we_assets, preset_dir);
        // An adapter that is of no use any more is let go here and chosen again.
        let bundle = match take_adapter().map(|chosen| build(Some(chosen))) {
            Some(Ok(bundle)) => bundle,
            _ => build(None)?,
        };
        if cfg!(windows) {
            *kept_adapter() = Some(bundle.gpu.chosen_adapter());
        }
        Ok(bundle)
    }

    fn build_on(
        chosen: Option<ChosenAdapter>,
        host: &DesktopHost,
        gpu_cfg: GpuContextConfig,
        scene_path: &Path,
        we_assets: Option<&Path>,
        preset_dir: Option<&Path>,
    ) -> Result<Self, String> {
        let started = Instant::now();
        let instance = chosen.as_ref().map_or_else(
            || GpuContext::create_instance(gpu_cfg),
            |chosen| chosen.instance().clone(),
        );
        let open = |surface: Option<&_>| {
            match chosen {
                Some(chosen) => GpuContext::on_adapter(chosen, gpu_cfg),
                None => GpuContext::new(instance.clone(), surface, gpu_cfg),
            }
            .map_err(|e| e.to_string())
        };
        let first_win = host
            .windows()
            .first()
            .ok_or_else(|| "no monitor windows created by DesktopHost".to_string())?;

        #[cfg(windows)]
        let use_blt = gpu_cfg.dx12_presentation == Dx12PresentationMode::BltSwapchain;
        #[cfg(not(windows))]
        let use_blt = false;

        let mut surfaces = HashMap::new();
        let first_dev = first_win.monitor().device_name.clone();
        let first_w = first_win.monitor().bounds.width();
        let first_h = first_win.monitor().bounds.height();

        let (gpu, first_ms) = if use_blt {
            #[cfg(windows)]
            {
                let gpu = open(None)?;
                let ms = SceneMonitorSurface::new_d3d11_blt(
                    &gpu,
                    first_win.hwnd_isize(),
                    first_w,
                    first_h,
                )
                .map_err(|e| e.to_string())?;
                (gpu, ms)
            }
            #[cfg(not(windows))]
            unreachable!()
        } else {
            // SAFETY: `surfaces` are always dropped before `DesktopHost` drops windows.
            let first_surface =
                unsafe { GpuContext::create_surface_for_window(&instance, first_win) }
                    .map_err(|e| e.to_string())?;
            let gpu = open(Some(&first_surface))?;
            let ms = SceneMonitorSurface::new(&gpu, first_surface, first_w, first_h)
                .map_err(|e| e.to_string())?;
            (gpu, ms)
        };
        let device_ms = started.elapsed().as_millis();
        let _awake = gpu.keep_awake();
        let target_format = first_ms.format();
        surfaces.insert(first_dev.clone(), first_ms);

        let mut max_w = first_w.max(1);
        let mut max_h = first_h.max(1);
        for win in host.windows().iter().skip(1) {
            let dev = win.monitor().device_name.clone();
            let mw = win.monitor().bounds.width().max(1);
            let mh = win.monitor().bounds.height().max(1);
            max_w = max_w.max(mw);
            max_h = max_h.max(mh);
            let ms = if use_blt {
                #[cfg(windows)]
                {
                    SceneMonitorSurface::new_d3d11_blt(&gpu, win.hwnd_isize(), mw, mh)
                        .map_err(|e| e.to_string())?
                }
                #[cfg(not(windows))]
                unreachable!()
            } else {
                // SAFETY: `surfaces` are always dropped before `DesktopHost` drops windows.
                let surf = unsafe { GpuContext::create_surface_for_window(gpu.instance(), win) }
                    .map_err(|e| e.to_string())?;
                SceneMonitorSurface::new(&gpu, surf, mw, mh).map_err(|e| e.to_string())?
            };
            surfaces.insert(dev, ms);
        }

        let mut assets =
            SceneAssetSource::open(scene_path, we_assets).map_err(|e| e.to_string())?;
        let mut quality = SceneQualityConfig::default();
        let mut merged_overrides = std::collections::BTreeMap::new();
        if let Some(pdir) = preset_dir
            && let Ok(pproj) = frame_scene::WallpaperProject::load_from_dir(pdir)
        {
            merged_overrides.extend(pproj.preset_overrides());
        }
        if let Ok(settings) =
            frame_scene::AppSettings::load_or_default(&frame_scene::AppSettings::default_path())
        {
            quality = SceneQualityConfig::from_settings(&settings);
            let disp = settings.display_override_for_path(preset_dir.unwrap_or(scene_path));
            quality.alignment = SceneAlignment::parse(&disp.alignment);
            quality.position = [disp.position_x, disp.position_y];
            quality.color = frame_render::ColorAdjustments::from_display_override(&disp);
            merged_overrides.extend(settings.property_overrides_for_path(scene_path));
            if let Some(pdir) = preset_dir {
                merged_overrides.extend(settings.property_overrides_for_path(pdir));
            }
        }
        if !merged_overrides.is_empty() {
            assets = assets.with_user_property_overrides(merged_overrides);
        }
        let renderer = SceneRenderer::load_for_viewport_with_quality(
            &gpu,
            &assets,
            target_format,
            Some((max_w, max_h)),
            quality,
        )
        .map_err(|e| e.to_string())?;
        drop(assets);
        renderer.run_script_gc();
        trim_process_working_set();
        #[cfg(windows)]
        let shaders = frame_render::shader_store::finish_load().map_or(String::new(), |shaders| {
            format!(
                ", {} shaders from the cache, {} compiled, {} KB written",
                shaders.reused,
                shaders.compiled,
                shaders.written.div_ceil(1024)
            )
        });
        #[cfg(not(windows))]
        let shaders = "";
        println!(
            "Scene loaded in {} ms ({device_ms} ms for the graphics device{shaders})",
            started.elapsed().as_millis()
        );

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
                    (w.monitor().bounds.width(), w.monitor().bounds.height()),
                )
            })
            .collect();
        self.surfaces
            .retain(|name, _| active.contains_key(name.as_str()));

        for win in host.windows() {
            let name = win.monitor().device_name.as_str();
            let w = win.monitor().bounds.width();
            let h = win.monitor().bounds.height();
            if let Some(ms) = self.surfaces.get_mut(name) {
                ms.resize(&self.gpu, w, h);
            } else {
                #[cfg(windows)]
                let use_blt =
                    self.gpu.summary().dx12_presentation == Dx12PresentationMode::BltSwapchain;
                #[cfg(not(windows))]
                let use_blt = false;
                let ms = if use_blt {
                    #[cfg(windows)]
                    {
                        SceneMonitorSurface::new_d3d11_blt(&self.gpu, win.hwnd_isize(), w, h)
                            .map_err(|e| e.to_string())?
                    }
                    #[cfg(not(windows))]
                    unreachable!()
                } else {
                    // SAFETY: `surfaces` are always dropped before `DesktopHost` drops windows.
                    let surf =
                        unsafe { GpuContext::create_surface_for_window(self.gpu.instance(), win) }
                            .map_err(|e| e.to_string())?;
                    SceneMonitorSurface::new(&self.gpu, surf, w, h).map_err(|e| e.to_string())?
                };
                self.surfaces.insert(name.to_string(), ms);
            }
        }
        Ok(())
    }
}

/// The last picture of each window, on screen while the scene is not loaded ("Create wallpaper
/// cache"). The copy on disk is for when the wallpaper starts.
#[cfg(windows)]
struct LastFrames {
    /// `None` when the setting is off.
    dir: Option<PathBuf>,
    /// By monitor, with the frames the scene has drawn under it since it came back.
    shown: HashMap<String, (StillFrame, u8)>,
    saved_at: Option<Instant>,
}

#[cfg(windows)]
impl LastFrames {
    /// The copy on disk is not written more often than this, to spare the drive.
    const SAVE_INTERVAL: Duration = Duration::from_secs(10 * 60);
    /// By then the first frame of the scene is on screen, not only on its way.
    const FRAMES_UNDER: u8 = 3;

    fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            shown: HashMap::new(),
            saved_at: None,
        }
    }

    fn show_saved(&mut self, host: &DesktopHost) {
        let Some(dir) = self.dir.clone() else { return };
        for win in host.windows() {
            let bounds = win.monitor().bounds;
            if let Some(picture) = Picture::load(&dir, bounds.width(), bounds.height()) {
                self.show(&win.monitor().device_name, win.hwnd_isize(), &picture);
            }
        }
    }

    /// Leaves in each window what the scene shows now.
    fn keep(&mut self, host: &DesktopHost, bundle: &SceneRenderBundle, time_sec: f32) {
        let Some(dir) = self.dir.clone() else { return };
        let started = Instant::now();
        let save = self
            .saved_at
            .is_none_or(|at| at.elapsed() >= Self::SAVE_INTERVAL);
        let mut written = 0;
        for win in host.windows() {
            let monitor = win.monitor();
            let cursor = host
                .last_cursor()
                .filter(|c| c.monitor_device == monitor.device_name)
                .map(|c| c.normalized_xy);
            let (w, h) = (monitor.bounds.width(), monitor.bounds.height());
            let captured = bundle
                .renderer
                .capture_frame(&bundle.gpu, w, h, time_sec, cursor);
            match captured {
                Ok(picture) => {
                    self.show(&monitor.device_name, win.hwnd_isize(), &picture);
                    if save {
                        match picture.save(&dir) {
                            Ok(bytes) => written += bytes,
                            Err(err) => eprintln!("Could not save the last frame: {err}"),
                        }
                        self.saved_at = Some(started);
                    }
                }
                Err(err) => eprintln!("Could not keep the last frame: {err}"),
            }
        }
        println!(
            "Last frame kept in {} ms, {} KB written",
            started.elapsed().as_millis(),
            written.div_ceil(1024)
        );
    }

    fn show(&mut self, device: &str, hwnd: isize, picture: &Picture) {
        // A window has room for one.
        self.shown.remove(device);
        match StillFrame::show(hwnd, picture) {
            Ok(still) => {
                self.shown.insert(device.to_string(), (still, 0));
            }
            Err(err) => eprintln!("Could not show the last frame: {err}"),
        }
    }

    /// The scene has drawn a frame on `device`. `last` when it will not draw more.
    fn painted(&mut self, device: &str, last: bool) {
        if let Some((_, frames)) = self.shown.get_mut(device) {
            *frames += 1;
            if last || *frames >= Self::FRAMES_UNDER {
                self.shown.remove(device);
            }
        }
    }

    fn clear(&mut self) {
        self.shown.clear();
    }
}

/// `frame-tools run-scene <scene-dir-or-pkg> [--fps 30] [--seconds N] [--we-assets <path>] [--synthetic] [--no-pause] [--high-perf] [--mute] [--volume 0..100]`
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn cmd_run_scene(args: &[String]) -> Result<(), String> {
    let scene_path = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            "Usage: frame-tools run-scene <scene-dir-or-pkg> [--fps 30] [--seconds N] [--we-assets <path>] [--synthetic] [--no-pause] [--high-perf] [--mute] [--volume 0..100]"
                .to_string()
        })?;

    let fps = parse_u64_flag(args, "--fps", 30).clamp(1, 240);
    let max_seconds = parse_opt_u64_flag(args, "--seconds");
    let synthetic = has_flag(args, "--synthetic");
    let high_perf = has_flag(args, "--high-perf");
    let no_pause = has_flag(args, "--no-pause") || synthetic;
    let no_tray = has_flag(args, "--no-tray") || synthetic;
    let mut muted = has_flag(args, "--mute") || synthetic;
    let volume_pct = parse_u64_flag(args, "--volume", 100).min(100);
    let we_assets = parse_str_flag(args, "--we-assets").map(PathBuf::from);
    let preset_dir = parse_str_flag(args, "--preset-dir").map(PathBuf::from);

    let dpi_status = enable_per_monitor_dpi_awareness();
    let stop_flag = install_ctrlc_flag()?;

    let saved_settings =
        frame_scene::AppSettings::load_or_default(&frame_scene::AppSettings::default_path())
            .unwrap_or_default();
    let playback_speed = parse_str_flag(args, "--speed")
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or_else(|| {
            saved_settings
                .display_override_for_path(&scene_path)
                .playback_speed
        })
        .clamp(0.25, 2.0);
    let pause_policy = if no_pause {
        PausePolicy::disabled()
    } else {
        crate::build_pause_policy(&saved_settings, FullscreenPauseScope::PerMonitor)
    };

    let presentation_flag = parse_str_flag(args, "--presentation");
    let backend_flag = parse_str_flag(args, "--backend");
    let backend = resolve_graphics_backend(backend_flag)?;
    let explicit_hwnd_or_vulkan = matches!(
        presentation_flag.map(str::to_ascii_lowercase).as_deref(),
        Some("hwnd" | "blt")
    ) || backend == GraphicsBackendPreference::Vulkan;
    let composition_hint = if explicit_hwnd_or_vulkan {
        SurfaceCompositionHint::LayeredChild
    } else {
        SurfaceCompositionHint::DirectCompositionChild
    };

    // Use lightweight per-frame `GetCursorPos` sampling instead of 1000 Hz `WM_INPUT`
    // interrupts so moving the mouse or dragging windows never wakes the host thread early
    // or causes uncapped FPS / GPU spikes.
    let mut ready_event = parse_str_flag(args, "--ready-event").map(str::to_string);
    let span_all = has_flag(args, "--span");
    let host_cfg = DesktopHostConfig {
        composition_hint,
        pause_policy,
        enable_raw_mouse_input: false,
        synthetic_host: synthetic,
        target_monitor: parse_str_flag(args, "--monitor").map(str::to_string),
        start_hidden: ready_event.is_some(),
        span_all_monitors: span_all,
    };
    let mut host = DesktopHost::new(host_cfg)
        .map_err(|e| crate::host_error(e, parse_str_flag(args, "--monitor")))?;
    let mut transition = crate::transition::Transition::show(args, &host);
    let dx12_presentation = resolve_dx12_presentation(presentation_flag, host.embed_target().mode)?;

    let gpu_cfg = GpuContextConfig {
        backend,
        dx12_presentation,
        power_profile: if high_perf {
            GpuPowerProfile::HighPerformance
        } else {
            GpuPowerProfile::LowPower
        },
        allow_software_fallback: true,
    };
    #[cfg(windows)]
    let mut last_frames = {
        let dir = saved_settings
            .uses_wallpaper_cache()
            .then(|| {
                frame_scene::wallpaper_cache::dir_for(preset_dir.as_deref().unwrap_or(&scene_path))
            })
            .flatten();
        if let Some(ref dir) = dir {
            frame_render::shader_store::use_cache_dir(dir);
        }
        let composed = dx12_presentation == Dx12PresentationMode::DirectCompositionVisual;
        LastFrames::new(dir.filter(|_| composed && backend == GraphicsBackendPreference::Dx12))
    };
    // Without a wallpaper to replace, the window is in view from the start.
    #[cfg(windows)]
    if ready_event.is_none() {
        last_frames.show_saved(&host);
    }
    let mut bundle = SceneRenderBundle::build(
        &host,
        gpu_cfg,
        &scene_path,
        we_assets.as_deref(),
        preset_dir.as_deref(),
    )?;
    let rep = bundle.renderer.report();

    println!("=== frame-rust Phase 4b Scene Runner ===");
    println!("Scene        : {}", scene_path.display());
    println!("DPI          : {dpi_status:?}");
    println!("Host Mode    : {:?}", host.embed_target().mode);
    #[cfg(windows)]
    let presentation = format!("{:?}", bundle.gpu.summary().dx12_presentation);
    #[cfg(target_os = "linux")]
    let presentation = "Wayland";
    println!(
        "GPU          : {} ({:?}, present={}, format={:?}, BC={})",
        bundle.gpu.summary().name,
        bundle.gpu.summary().backend,
        presentation,
        bundle.renderer.target_format(),
        bundle.gpu.supports_bc_compression()
    );
    println!(
        "Scene Stats  : ortho={}x{}, layers={} (skipped={}), effects={} ({} passes), particles={}, puppets={}, models3d={}, texts={}, scripts={}, sounds={}, lights={}, bc_tex={}, uncomp_tex={}, we_shaders={}",
        rep.ortho_size.0,
        rep.ortho_size.1,
        rep.rendered_layers,
        rep.skipped_layers.len(),
        rep.effects_loaded,
        rep.effect_passes_compiled,
        rep.particles_loaded,
        rep.puppets_loaded,
        rep.models_3d_loaded,
        rep.texts_loaded,
        rep.scripts_loaded,
        rep.sounds_loaded,
        rep.lights_loaded,
        rep.bc_textures,
        rep.uncompressed_textures,
        rep.we_shaders_compiled
    );
    println!(
        "Target FPS   : {fps} | Monitors: {} | Audio: {} | Media(SMTC): {}",
        bundle.surfaces.len(),
        if muted {
            "muted".to_string()
        } else {
            format!("{volume_pct}%")
        },
        bundle.renderer.uses_media()
    );
    println!("Press Ctrl-C to exit cleanly.");

    let mut audio_capture = bundle
        .renderer
        .uses_audio()
        .then(WasapiLoopbackCapture::start);
    let mut smtc_monitor = bundle.renderer.uses_media().then(start_media_monitor);
    let mut media_rev = 0u64;
    let master_vol = (volume_pct as f32 / 100.0).clamp(0.0, 1.0);
    // Added music plays instead of the scene's own sounds, at the wallpaper's volume.
    let own_music = crate::own_music::music_layer(args).map(|mut layer| {
        layer.volume = 1.0;
        layer
    });
    let sound_specs = match &own_music {
        Some(layer) => vec![layer.clone()],
        None => bundle.renderer.take_sound_specs(),
    };
    // Skip spinning up the sound decoding/playback thread completely when managed by `frame-ui`
    // (`--no-tray`) and muted/zero-volume — zero extra RAM and CPU.
    let spawn_sound =
        !synthetic && !sound_specs.is_empty() && !(no_tray && (muted || volume_pct == 0));
    let mut sound_player = spawn_sound
        .then(|| SceneSoundPlayer::start(sound_specs, if muted { 0.0 } else { master_vol }, muted));
    if let Some(ref mut sp) = sound_player {
        apply_sound_ops(sp, bundle.renderer.take_sound_ops());
    }
    let mut other_audio_mon =
        (!synthetic && saved_settings.mute_on_other_audio && sound_player.is_some())
            .then(crate::start_other_audio_monitor);
    let scene_label = scene_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Scene")
        .to_string();
    let mut tray = if !no_tray {
        let mut t = SystemTrayIcon::new(&format!("frame-rust — {scene_label}")).ok();
        if let Some(ref mut icon) = t {
            icon.update_status(false, muted, &format!("frame-rust — {scene_label}"));
        }
        t
    } else {
        None
    };
    let mut manual_paused = false;
    let free_vram_on_pause = saved_settings.pause_free_memory;
    let mut paused_since: Option<Instant> = None;
    let mut bundle_opt: Option<SceneRenderBundle> = Some(bundle);
    let start = Instant::now();
    let mut sim_time_sec = 0.0f32;
    let mut last_sim_tick: Option<Instant> = None;
    let frame_interval = Duration::from_secs_f64(1.0 / fps as f64);
    let pause_poll_interval = Duration::from_millis(500);
    let mut last_pause_check = Instant::now();
    let mut rendered_frames = 0u64;
    // Set to see what the scene's GPU memory is made of, a few seconds after it starts.
    let mut memory_report_due = std::env::var_os("FRAME_RUST_MEMORY_REPORT").is_some();
    let mut paused_ticks = 0u64;
    let mut was_all_paused = false;
    let mut static_frame_painted = false;
    let mut priority_lowered = false;
    let mut windows_revealed = ready_event.is_none();
    let mut next_frame = Instant::now();
    let mut unpainted = crate::unpainted_monitors(&host);
    let mut stalls = PresentStalls::default();
    let mut prev_lbutton_down = false;
    let mut prev_cursor_key: Option<(String, (i32, i32))> = None;
    // Enable hardware-latched Raw Input button capture on-demand for interactive scenes
    // (either SceneScript cursor handlers or `g_PointerState` shaders such as `cursorripple`).
    if !synthetic
        && bundle_opt
            .as_ref()
            .is_some_and(|b| b.renderer.needs_pointer_buttons())
    {
        let _ = host.enable_raw_mouse_input_now();
    }
    // Clear any latched primary-button state from before the wallpaper started.
    let _ = host.poll_left_mouse_button();
    let _ = host.take_raw_left_button_events();

    'run_loop: while !stop_flag.load(Ordering::Acquire) {
        transition.tick();
        if let Some(limit) = max_seconds
            && start.elapsed() >= Duration::from_secs(limit)
        {
            break;
        }

        // Wait cleanly until `next_frame` arrives, draining Win32 messages WITHOUT
        // rendering early on spurious window/input messages (strictly enforces `--fps`).
        let events = loop {
            if stop_flag.load(Ordering::Acquire) {
                break 'run_loop;
            }
            if let Some(limit) = max_seconds
                && start.elapsed() >= Duration::from_secs(limit)
            {
                break 'run_loop;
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
                                muted,
                                &format!(
                                    "frame-rust — {scene_label}{}",
                                    if manual_paused { " (Paused)" } else { "" }
                                ),
                            );
                        }
                        TrayCommand::ToggleMute => {
                            muted = !muted;
                            if let Some(ref mut sp) = sound_player {
                                sp.set_master_volume(if muted { 0.0 } else { master_vol });
                            }
                            t.update_status(
                                manual_paused,
                                muted,
                                &format!(
                                    "frame-rust — {scene_label}{}",
                                    if muted { " (Muted)" } else { "" }
                                ),
                            );
                        }
                        TrayCommand::Reload => {
                            println!("Reloading scene wallpaper...");
                            if let Some(ref mut sp) = sound_player {
                                sp.stop();
                            }
                            drop(bundle_opt.take());
                            let mut rebuilt = SceneRenderBundle::build(
                                &host,
                                gpu_cfg,
                                &scene_path,
                                we_assets.as_deref(),
                                preset_dir.as_deref(),
                            )?;
                            let specs = match &own_music {
                                Some(layer) => vec![layer.clone()],
                                None => rebuilt.renderer.take_sound_specs(),
                            };
                            sound_player = (!specs.is_empty()).then(|| {
                                SceneSoundPlayer::start(
                                    specs,
                                    if muted { 0.0 } else { master_vol },
                                    manual_paused,
                                )
                            });
                            if let Some(ref mut sp) = sound_player {
                                apply_sound_ops(sp, rebuilt.renderer.take_sound_ops());
                            }
                            sim_time_sec = rebuilt.renderer.resume_time(sim_time_sec);
                            bundle_opt = Some(rebuilt);
                            media_rev = 0;
                            static_frame_painted = false;
                        }
                        TrayCommand::Exit => {
                            stop_flag.store(true, Ordering::Release);
                            break 'run_loop;
                        }
                    }
                }
            }

            let now = Instant::now();
            // Coming back is what someone is waiting for.
            let check_pause = (cfg!(windows) && was_all_paused)
                || last_pause_check.elapsed() >= pause_poll_interval;
            if check_pause {
                last_pause_check = now;
            }

            let ev = host.poll_events(check_pause).map_err(|e| e.to_string())?;
            if ev.quit_requested {
                break 'run_loop;
            }
            if !ev.topology_diff.is_empty() || ev.explorer_reattached {
                if let Some(ref mut b) = bundle_opt {
                    b.sync_with_host(&host)?;
                } else if cfg!(target_os = "linux") {
                    // Unloaded by the free-memory pause: reload to paint the changed monitors;
                    // the pause branch below unloads again.
                    let mut rebuilt = SceneRenderBundle::build(
                        &host,
                        gpu_cfg,
                        &scene_path,
                        we_assets.as_deref(),
                        preset_dir.as_deref(),
                    )?;
                    let _ = rebuilt.renderer.take_sound_specs();
                    sim_time_sec = rebuilt.renderer.resume_time(sim_time_sec);
                    bundle_opt = Some(rebuilt);
                    media_rev = 0;
                }
                #[cfg(windows)]
                last_frames.clear();
                static_frame_painted = false;
                unpainted = crate::unpainted_monitors(&host);
            }
            if bundle_opt.as_ref().is_some_and(|b| b.gpu.is_device_lost()) {
                println!("GPU device lost detected; recreating scene GPU context...");
                drop(bundle_opt.take());
                drop(take_adapter());
                let mut rebuilt = SceneRenderBundle::build(
                    &host,
                    gpu_cfg,
                    &scene_path,
                    we_assets.as_deref(),
                    preset_dir.as_deref(),
                )?;
                // Sound player owns its decoded tracks independently; drop redundant reloaded bytes.
                let _ = rebuilt.renderer.take_sound_specs();
                if let Some(ref sp) = sound_player {
                    rebuilt.renderer.adopt_sound_states(&sp.layer_states());
                }
                sim_time_sec = rebuilt.renderer.resume_time(sim_time_sec);
                bundle_opt = Some(rebuilt);
                static_frame_painted = false;
                unpainted = crate::unpainted_monitors(&host);
                media_rev = 0;
            }
            if manual_paused || ev.all_monitors_paused() {
                if !was_all_paused && let Some(ref b) = bundle_opt {
                    b.renderer.set_pointer_buttons(false, false);
                    b.renderer.release_cursor();
                }
                // Clicks made while it is paused are not for the wallpaper.
                let _ = host.take_raw_left_button_events();
                prev_lbutton_down = host.poll_left_mouse_button().0;
                prev_cursor_key = None;
                let since = *paused_since.get_or_insert(now);
                if !windows_revealed || !unpainted.is_empty() {
                    // Paint one initial frame even if another window is maximized so the
                    // replacement wallpaper is already visible underneath before retiring the old worker.
                    if let Some(ref b) = bundle_opt {
                        for win in host.windows() {
                            let dev = &win.monitor().device_name;
                            if windows_revealed && !unpainted.contains(dev) {
                                continue;
                            }
                            if let Some(surf) = b.surfaces.get(dev)
                                && surf
                                    .render_scene_frame(&b.gpu, &b.renderer, sim_time_sec, None)
                                    .is_ok()
                            {
                                unpainted.remove(dev);
                            }
                        }
                    }
                    host.reveal_windows();
                    windows_revealed = true;
                }
                if let Some(ev_name) = ready_event.take() {
                    frame_desktop_host::signal_named_event(&ev_name);
                    transition.begin();
                }
                if !priority_lowered {
                    priority_lowered = true;
                    frame_desktop_host::lower_process_priority_below_normal();
                }
                if !was_all_paused {
                    was_all_paused = true;
                    // Drain in-flight GPU work, pause WASAPI FFT, run QuickJS GC, and trim working
                    // set once on pause transition so fullscreen games get maximum free CPU/RAM/VRAM.
                    if let Some(ref audio) = audio_capture {
                        audio.set_paused(true);
                    }
                    if let Some(ref b) = bundle_opt {
                        b.renderer.run_script_gc();
                        b.gpu.wait_idle();
                    }
                    trim_process_working_set();
                }
                // "Stop (free memory)" mode (#27): after 2s of continuous pause, drop the entire
                // GPU bundle (surfaces, textures, render targets, wgpu device) to free 100% of VRAM.
                if free_vram_on_pause
                    && bundle_opt.is_some()
                    && since.elapsed() >= Duration::from_secs(2)
                {
                    println!(
                        "Free-memory pause mode: unloading scene GPU resources after 2s pause..."
                    );
                    #[cfg(windows)]
                    if let Some(ref b) = bundle_opt {
                        last_frames.keep(&host, b, sim_time_sec);
                    }
                    bundle_opt = None;
                    static_frame_painted = false;
                    trim_process_working_set();
                }
                if let Some(ref mut sp) = sound_player {
                    sp.set_paused(true);
                }
                last_sim_tick = None;
                paused_ticks += 1;
                host.wait_for_events(RESUME_POLL_MS);
                next_frame = Instant::now();
                continue;
            }
            if was_all_paused {
                was_all_paused = false;
                paused_since = None;
                static_frame_painted = false;
                if bundle_opt.is_none() {
                    println!("Resuming from free-memory pause: rebuilding scene GPU bundle...");
                    let mut rebuilt = SceneRenderBundle::build(
                        &host,
                        gpu_cfg,
                        &scene_path,
                        we_assets.as_deref(),
                        preset_dir.as_deref(),
                    )?;
                    let _ = rebuilt.renderer.take_sound_specs();
                    if let Some(ref sp) = sound_player {
                        rebuilt.renderer.adopt_sound_states(&sp.layer_states());
                    }
                    sim_time_sec = rebuilt.renderer.resume_time(sim_time_sec);
                    bundle_opt = Some(rebuilt);
                    media_rev = 0;
                }
                if let Some(ref audio) = audio_capture {
                    audio.set_paused(false);
                }
                // The click that brought it back, and those made while it was being rebuilt.
                let _ = host.take_raw_left_button_events();
                prev_lbutton_down = host.poll_left_mouse_button().0;
            }
            if static_frame_painted
                && bundle_opt
                    .as_ref()
                    .is_some_and(|b| b.renderer.is_strictly_static())
            {
                if let Some(ref mut sp) = sound_player {
                    let other_audio_active = other_audio_mon
                        .as_ref()
                        .is_some_and(OtherAudioMonitor::is_other_app_playing);
                    let eff_muted = muted || ev.app_rule_mute || other_audio_active;
                    sp.set_master_volume(if eff_muted { 0.0 } else { master_vol });
                    sp.set_paused(eff_muted);
                    sp.tick();
                }
                last_sim_tick = None;
                host.wait_for_events(500);
                next_frame = Instant::now();
                continue;
            }

            if now >= next_frame {
                break ev;
            }
            host.wait_for_frame((next_frame - now).min(Duration::from_millis(250)));
        };

        let Some(bundle) = bundle_opt.as_mut() else {
            continue;
        };
        let other_audio_active = other_audio_mon
            .as_ref()
            .is_some_and(OtherAudioMonitor::is_other_app_playing);
        let eff_muted = muted || events.app_rule_mute || other_audio_active;
        if let Some(ref mut sp) = sound_player {
            sp.set_master_volume(if eff_muted { 0.0 } else { master_vol });
            sp.set_paused(eff_muted);
            sp.tick();
        }
        // Advance `next_frame` cleanly (drift-free, never bursts multiple catch-up frames).
        let now = Instant::now();
        next_frame = (next_frame + frame_interval).max(now);

        if let Some(prev) = last_sim_tick {
            let dt = now.duration_since(prev).as_secs_f32().clamp(0.0, 0.25);
            sim_time_sec += dt * playback_speed;
        }
        last_sim_tick = Some(now);
        let elapsed = sim_time_sec;
        if let Some(ref audio) = audio_capture {
            bundle.renderer.set_audio_spectrum(audio.snapshot());
        }
        if let Some(ref smtc) = smtc_monitor
            && let Some(snap) = smtc.snapshot_if_changed(&mut media_rev)
        {
            bundle.renderer.dispatch_media(&bundle.gpu, &snap);
        }
        bundle.renderer.fit_effect_targets(&bundle.gpu, elapsed);
        let cursor = if bundle.renderer.needs_cursor_tracking() {
            host.sample_cursor_now().cloned()
        } else {
            None
        };
        let cursor_key = cursor.as_ref().map(scene_cursor_key);
        let cursor_moved = prev_cursor_key
            .as_ref()
            .map(|(monitor, xy)| (monitor.as_str(), *xy))
            != cursor_key;
        if bundle.renderer.needs_pointer_buttons() {
            let (raw_downs, raw_ups) = host.take_raw_left_button_events();
            let (lbutton_down, lbutton_pressed) = host.poll_left_mouse_button();
            if let Some(ref c) = cursor
                && c.over_desktop
                && (!cfg!(target_os = "linux")
                    || !events
                        .pause_states
                        .get(&c.monitor_device)
                        .is_some_and(|r| r.is_paused()))
            {
                let triggered_down = raw_downs > 0
                    || (lbutton_down && !prev_lbutton_down)
                    || (!prev_lbutton_down && lbutton_pressed);
                let triggered_up = raw_ups > 0 || (!lbutton_down && prev_lbutton_down);
                bundle
                    .renderer
                    .set_pointer_buttons(lbutton_down, triggered_down);
                if triggered_down {
                    bundle
                        .renderer
                        .dispatch_cursor_down(c.normalized_xy.0, c.normalized_xy.1);
                }
                if cursor_moved {
                    bundle
                        .renderer
                        .dispatch_cursor_move(c.normalized_xy.0, c.normalized_xy.1);
                    prev_cursor_key = cursor_key.map(|(monitor, xy)| (monitor.to_owned(), xy));
                }
                if triggered_up {
                    bundle
                        .renderer
                        .dispatch_cursor_up(c.normalized_xy.0, c.normalized_xy.1);
                }
                prev_lbutton_down = lbutton_down;
            } else {
                bundle.renderer.set_pointer_buttons(false, false);
                #[cfg(windows)]
                if !lbutton_down {
                    prev_lbutton_down = false;
                    bundle.renderer.release_cursor();
                }
                #[cfg(target_os = "linux")]
                {
                    bundle.renderer.release_cursor();
                    prev_lbutton_down = lbutton_down;
                    if let Some(ref c) = cursor
                        && cursor_moved
                    {
                        bundle
                            .renderer
                            .dispatch_cursor_move(c.normalized_xy.0, c.normalized_xy.1);
                        prev_cursor_key = cursor_key.map(|(monitor, xy)| (monitor.to_owned(), xy));
                    } else if cursor.is_none() {
                        prev_cursor_key = None;
                    }
                }
            }
        } else if let Some(ref c) = cursor
            && (c.over_desktop || cfg!(target_os = "linux"))
            && cursor_moved
        {
            bundle
                .renderer
                .dispatch_cursor_move(c.normalized_xy.0, c.normalized_xy.1);
            prev_cursor_key = cursor_key.map(|(monitor, xy)| (monitor.to_owned(), xy));
        }
        let over_wallpaper = cursor
            .as_ref()
            .filter(|c| c.over_desktop || cfg!(target_os = "linux"));
        bundle
            .renderer
            .follow_cursor(over_wallpaper.map(|c| c.normalized_xy));
        let mut any_rendered = false;
        let mut all_rendered = !host.windows().is_empty();

        for win in host.windows() {
            let dev = &win.monitor().device_name;
            if events.pause_states.get(dev).is_some_and(|r| r.is_paused()) {
                all_rendered = false;
                if !unpainted.contains(dev) {
                    continue;
                }
            }
            let cursor_norm = cursor.as_ref().and_then(|c| {
                if c.monitor_device == *dev {
                    Some(c.normalized_xy)
                } else {
                    None
                }
            });
            if let Some(surf) = bundle.surfaces.get(dev) {
                let outcome =
                    surf.render_scene_frame(&bundle.gpu, &bundle.renderer, elapsed, cursor_norm);
                stalls.observe(dev, &outcome);
                match outcome {
                    Ok(()) => {
                        any_rendered = true;
                        unpainted.remove(dev);
                        #[cfg(windows)]
                        last_frames.painted(dev, bundle.renderer.is_strictly_static());
                    }
                    Err(err) => {
                        all_rendered = false;
                        eprintln!("Monitor {dev} render warning: {err}");
                    }
                }
            } else {
                all_rendered = false;
            }
        }
        if stalls.recover(&mut host, |dev| {
            bundle.surfaces.remove(dev);
        })? {
            bundle.sync_with_host(&host)?;
            static_frame_painted = false;
            unpainted = crate::unpainted_monitors(&host);
        }
        if any_rendered {
            rendered_frames += 1;
            if memory_report_due && start.elapsed() >= Duration::from_secs(6) {
                memory_report_due = false;
                if let Some(report) = bundle.gpu.memory_report() {
                    println!("{report}");
                }
            }
            if all_rendered && bundle.renderer.is_strictly_static() {
                static_frame_painted = true;
                bundle.gpu.wait_idle();
                trim_process_working_set();
            }
            if rendered_frames == 1 {
                if !windows_revealed {
                    host.reveal_windows();
                    windows_revealed = true;
                }
                if let Some(ev_name) = ready_event.take() {
                    frame_desktop_host::signal_named_event(&ev_name);
                    transition.begin();
                }
                if !priority_lowered {
                    priority_lowered = true;
                    frame_desktop_host::lower_process_priority_below_normal();
                }
            }
        }
        // Drained without a player too, or the queue would only grow.
        let sound_ops = bundle.renderer.take_sound_ops();
        if let Some(ref mut sp) = sound_player {
            apply_sound_ops(sp, sound_ops);
            for (name, playing) in sp.playing_changes() {
                bundle.renderer.set_sound_playing(&name, playing);
            }
        }
    }

    if let Some(ref mut mon) = other_audio_mon {
        mon.stop();
    }
    if let Some(ref mut sp) = sound_player {
        sp.stop();
    }
    if let Some(ref mut smtc) = smtc_monitor {
        smtc.stop();
    }
    if let Some(ref mut audio) = audio_capture {
        audio.stop();
    }
    // Explicit teardown ordering: drop tray & wgpu surfaces/renderer/gpu BEFORE DesktopHost HWNDs.
    #[cfg(windows)]
    last_frames.clear();
    drop(tray);
    drop(bundle_opt);
    drop(host);

    println!(
        "Clean shutdown complete: rendered_frames={rendered_frames}, paused_ticks={paused_ticks}, elapsed={:.2}s",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}

fn parse_size_flag(args: &[String], flag: &str) -> Option<(u32, u32)> {
    let raw = parse_str_flag(args, flag)?;
    let (w, h) = raw.split_once('x').or_else(|| raw.split_once('X'))?;
    let w = w.trim().parse::<u32>().ok()?;
    let h = h.trim().parse::<u32>().ok()?;
    (w > 0 && h > 0).then_some((w, h))
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn resolve_graphics_backend(
    flag: Option<&str>,
) -> Result<GraphicsBackendPreference, String> {
    match flag.map(str::to_ascii_lowercase).as_deref() {
        None | Some("auto") => {
            #[cfg(windows)]
            {
                Ok(GraphicsBackendPreference::Dx12)
            }
            #[cfg(not(windows))]
            {
                Ok(GraphicsBackendPreference::Vulkan)
            }
        }
        Some("dx12") => Ok(GraphicsBackendPreference::Dx12),
        Some("vulkan") => Ok(GraphicsBackendPreference::Vulkan),
        Some(other) => Err(format!(
            "invalid --backend `{other}` (use auto|dx12|vulkan)"
        )),
    }
}

/// Chooses the DX12 swapchain presentation strategy.
///
/// On Windows 11 24H2 `RaisedDesktopProgmanChild` (where our child HWND has
/// `WS_EX_NOREDIRECTIONBITMAP`), `DirectCompositionVisual` (`DxgiFromVisual`) is required so
/// `SHELLDLL_DefView` desktop icons compose cleanly above the wallpaper.
///
/// On classic Windows 10 / Windows 11 <=23H2 (`ClassicWorkerWSibling`), the child HWND lives
/// inside a sibling `WorkerW` without `WS_EX_NOREDIRECTIONBITMAP`; using a DirectComposition
/// visual swapchain there can trigger DWM/driver plane arbitration flickers over app windows
/// on multi-monitor setups (see issue #30), so default to `HwndSwapchain` (`DxgiFromHwnd`).
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn resolve_dx12_presentation(
    flag: Option<&str>,
    mode: frame_desktop_host::EmbeddingMode,
) -> Result<Dx12PresentationMode, String> {
    match flag.map(str::to_ascii_lowercase).as_deref() {
        None | Some("auto") => {
            #[cfg(windows)]
            {
                match mode {
                    frame_desktop_host::EmbeddingMode::RaisedDesktopProgmanChild => {
                        Ok(Dx12PresentationMode::DirectCompositionVisual)
                    }
                    frame_desktop_host::EmbeddingMode::ClassicWorkerWSibling
                    | frame_desktop_host::EmbeddingMode::ProgmanChildWorkerWFallback => {
                        Ok(Dx12PresentationMode::HwndSwapchain)
                    }
                }
            }
            #[cfg(not(windows))]
            {
                let _ = mode;
                Ok(Dx12PresentationMode::DirectCompositionVisual)
            }
        }
        Some("visual") => Ok(Dx12PresentationMode::DirectCompositionVisual),
        Some("hwnd") => Ok(Dx12PresentationMode::HwndSwapchain),
        Some("blt") => Ok(Dx12PresentationMode::BltSwapchain),
        Some(other) => Err(format!(
            "invalid --presentation `{other}` (use auto|visual|hwnd|blt)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn scene_cursor_key_distinguishes_linux_outputs() {
        let first = frame_desktop_host::CursorSnapshot {
            monitor_device: "A".into(),
            screen_xy: (2000, 100),
            local_px: (100, 100),
            normalized_xy: (0.1, 0.1),
            over_desktop: false,
        };
        let mut second = first.clone();
        second.monitor_device = "B".into();
        assert_eq!(
            scene_cursor_key(&first) == scene_cursor_key(&second),
            cfg!(windows)
        );
        second.local_px = (120, 100);
        assert_ne!(scene_cursor_key(&first), scene_cursor_key(&second));
    }

    #[cfg(windows)]
    #[test]
    fn auto_presentation_uses_hwnd_on_classic_win10_and_visual_on_24h2() {
        use frame_desktop_host::EmbeddingMode;

        assert_eq!(
            resolve_dx12_presentation(None, EmbeddingMode::RaisedDesktopProgmanChild),
            Ok(Dx12PresentationMode::DirectCompositionVisual)
        );
        assert_eq!(
            resolve_dx12_presentation(Some("auto"), EmbeddingMode::ClassicWorkerWSibling),
            Ok(Dx12PresentationMode::HwndSwapchain)
        );
        assert_eq!(
            resolve_dx12_presentation(None, EmbeddingMode::ProgmanChildWorkerWFallback),
            Ok(Dx12PresentationMode::HwndSwapchain)
        );
        assert_eq!(
            resolve_dx12_presentation(Some("visual"), EmbeddingMode::ClassicWorkerWSibling),
            Ok(Dx12PresentationMode::DirectCompositionVisual)
        );
        assert_eq!(
            resolve_dx12_presentation(Some("hwnd"), EmbeddingMode::RaisedDesktopProgmanChild),
            Ok(Dx12PresentationMode::HwndSwapchain)
        );
        assert_eq!(
            resolve_dx12_presentation(Some("blt"), EmbeddingMode::ClassicWorkerWSibling),
            Ok(Dx12PresentationMode::BltSwapchain)
        );
        assert!(
            resolve_dx12_presentation(Some("bogus"), EmbeddingMode::ClassicWorkerWSibling).is_err()
        );
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn graphics_backend_flag_parses_overrides() {
        assert_eq!(
            resolve_graphics_backend(Some("dx12")),
            Ok(GraphicsBackendPreference::Dx12)
        );
        assert_eq!(
            resolve_graphics_backend(Some("VULKAN")),
            Ok(GraphicsBackendPreference::Vulkan)
        );
        assert!(resolve_graphics_backend(Some("opengl")).is_err());
    }
}
