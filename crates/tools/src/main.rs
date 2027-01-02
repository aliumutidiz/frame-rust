//! Developer CLI utilities (desktop embedding probes, GPU swapchain
//! benchmarks, Phase 1 animated color runner, Phase 2 video runner, and future format tools).

#[cfg(any(windows, target_os = "linux"))]
mod audio_owner;
#[cfg(windows)]
mod clone_show;
#[cfg(windows)]
mod hd_cover;
#[cfg(target_os = "linux")]
mod linux;
mod live2d;
#[cfg(any(windows, target_os = "linux"))]
mod live_sound;
#[cfg(any(windows, target_os = "linux"))]
mod music;
#[cfg(any(windows, target_os = "linux"))]
mod own_music;
#[cfg(any(windows, target_os = "linux"))]
mod phase3;
mod phase4a;
mod phase4b;
mod phase5;
#[cfg(any(windows, target_os = "linux"))]
mod play_limit;
mod present_stall;
#[cfg(any(windows, target_os = "linux"))]
mod sound_rules;
#[cfg(windows)]
mod stall_watch;
#[cfg(target_os = "linux")]
mod still_picture;
#[cfg(any(windows, target_os = "linux"))]
mod stream;
mod transition;
#[cfg(windows)]
mod video_rest;
#[cfg(windows)]
mod widgets;

#[cfg(any(windows, target_os = "linux"))]
use std::collections::HashMap;
use std::env;
#[cfg(any(windows, target_os = "linux"))]
use std::path::{Path, PathBuf};
use std::process::ExitCode;
#[cfg(any(windows, target_os = "linux"))]
use std::sync::Arc;
#[cfg(any(windows, target_os = "linux"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(windows, target_os = "linux"))]
use std::thread;
#[cfg(any(windows, target_os = "linux"))]
use std::time::{Duration, Instant};

#[cfg(any(windows, target_os = "linux"))]
#[cfg(any(windows, target_os = "linux"))]
use frame_desktop_host::{
    AppPauseRule, AppRuleBehavior, DesktopHost, DesktopHostConfig, FullscreenPauseScope,
    PausePolicy, SurfaceCompositionHint, WallpaperWindow,
};
#[cfg(windows)]
use frame_desktop_host::{
    MonitorInfo, PixelRect, Synthetic24h2Host, enable_per_monitor_dpi_awareness,
    enumerate_monitors, inspect_desktop_hierarchy, list_top_level_shell_windows,
    probe_and_prepare_desktop, refresh_desktop_surface,
};
#[cfg(any(windows, target_os = "linux"))]
use frame_render::{
    AnimatedColorPipeline, Dx12PresentationMode, GpuContext, GpuContextConfig, GpuPowerProfile,
    GraphicsBackendPreference, MonitorSurface,
};
#[cfg(any(windows, target_os = "linux"))]
use frame_scene::WallpaperProject;
#[cfg(any(windows, target_os = "linux"))]
use frame_video::{
    MpvLibrary, MpvRenderBackend, VideoPlayer, VideoPlayerConfig, VideoScaleMode,
    VideoScalingQuality,
};

/// Bind each player to its own output, including after monitor hotplug.
#[cfg(any(windows, target_os = "linux"))]
fn attach_video(
    lib: &Arc<MpvLibrary>,
    win: &WallpaperWindow,
    config: VideoPlayerConfig,
) -> frame_video::Result<VideoPlayer> {
    #[cfg(target_os = "linux")]
    let config = VideoPlayerConfig {
        plasma_shm: win.plasma_shm_target(),
        ..config
    };
    let bounds = win.monitor().bounds;
    VideoPlayer::attach_to_window(lib, win, bounds.width(), bounds.height(), config)
}

/// Lets the `players`, and those that `config` is for, play at another volume.
#[cfg(any(windows, target_os = "linux"))]
fn set_volume(
    players: &mut HashMap<String, VideoPlayer>,
    config: &mut VideoPlayerConfig,
    sound: frame_scene::WallpaperSound,
) {
    config.volume = f64::from(sound.volume);
    for (name, player) in players {
        if let Err(err) = player.set_volume(config.volume) {
            eprintln!("Volume update warning on {name}: {err}");
        }
    }
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unexpected panic");
        eprintln!("Worker panic at {loc}: {msg}");
    }));

    // A video library that cannot load must end in our own message, not in a Windows box (#167).
    #[cfg(windows)]
    frame_desktop_host::system::suppress_loader_error_dialogs();

    #[cfg(target_os = "linux")]
    linux::init_logging();

    // Lossy, so that a file name that is not Unicode is reported as missing instead of a panic.
    let args: Vec<String> = env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let cmd = args.first().map(String::as_str).unwrap_or("help");

    let result = match cmd {
        #[cfg(windows)]
        "probe-desktop" => cmd_probe_desktop(),
        #[cfg(target_os = "linux")]
        "probe-desktop" => linux::cmd_probe_desktop(),
        #[cfg(windows)]
        "test-gdi-embed" => {
            let secs = parse_u64_flag(&args[1..], "--seconds", 2);
            cmd_test_gdi_embed(secs)
        }
        #[cfg(windows)]
        "bench-wgpu-24h2" => cmd_bench_wgpu_24h2(),
        #[cfg(any(windows, target_os = "linux"))]
        "run-color" => cmd_run_color(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "run-video" => cmd_run_video(&args[1..]),
        #[cfg(target_os = "linux")]
        "still-frame" => still_picture::cmd_still_frame(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "video-thumb" => cmd_video_thumb(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "run-stream" => stream::cmd_run_stream(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "probe-libmpv" => stream::cmd_probe_libmpv(&args[1..]),
        #[cfg(windows)]
        "bench-video" => cmd_bench_video(&args[1..]),
        #[cfg(target_os = "linux")]
        "bench-video" => linux::cmd_bench_video(&args[1..]),
        "pkg-extract" => phase4a::cmd_pkg_extract(&args[1..]),
        "tex-to-png" => phase4a::cmd_tex_to_png(&args[1..]),
        "scene-dump" => phase4a::cmd_scene_dump(&args[1..]),
        "shader-audit" => phase4a::cmd_shader_audit(&args[1..]),
        "render-scene" => phase4b::cmd_render_scene(&args[1..]),
        "compare" => phase4b::cmd_compare(&args[1..]),
        #[cfg(windows)]
        "widgets" => widgets::cmd_widgets(&args[1..]),
        #[cfg(windows)]
        "render-widget" => widgets::cmd_render_widget(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "run-scene" => phase4b::cmd_run_scene(&args[1..]),
        "render-live2d" => live2d::cmd_render_live2d(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "run-live2d" => live2d::cmd_run_live2d(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "run-music" => music::cmd_run_music(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "run-web" => phase3::cmd_run_web(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "test-web-shim" => phase3::cmd_test_web_shim(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "probe-audio" => cmd_probe_audio(&args[1..]),
        "list-library" => phase5::cmd_list_library(&args[1..]),
        "show-config" => phase5::cmd_show_config(&args[1..]),
        #[cfg(windows)]
        "run-app" => phase5::cmd_run_app(&args[1..]),
        #[cfg(any(windows, target_os = "linux"))]
        "run-wallpaper" => phase5::cmd_run_wallpaper(&args[1..]),
        #[cfg(windows)]
        "icon-guard" => cmd_icon_guard(&args[1..]),
        #[cfg(all(not(windows), not(target_os = "linux")))]
        "probe-desktop" | "test-gdi-embed" | "bench-wgpu-24h2" | "run-color" | "run-video"
        | "video-thumb" | "bench-video" | "run-scene" | "run-live2d" | "run-music" | "run-web"
        | "test-web-shim" | "probe-audio" | "run-app" | "run-wallpaper" => Err(format!(
            "{cmd} is unsupported on this platform; only headless commands are available"
        )),
        #[cfg(target_os = "linux")]
        "test-gdi-embed" => Err(format!(
            "{cmd} is unsupported on this platform: GDI is Windows-only (use `run-color` to test \
             wallpaper placement)"
        )),
        #[cfg(target_os = "linux")]
        "bench-wgpu-24h2" => Err(format!(
            "{cmd} is unsupported on this platform: it compares Windows 11 24H2 swapchain styles; \
             Linux always renders with Vulkan on Wayland"
        )),
        #[cfg(target_os = "linux")]
        "run-app" => Err(format!(
            "{cmd} is unsupported on this platform. {}",
            linux::APP_UNSUPPORTED
        )),
        "help" | "--help" | "-h" => {
            print_help();
            Ok(())
        }
        other => {
            eprintln!("Unknown subcommand: {other}");
            print_help();
            Err(format!("unknown command: {other}"))
        }
    };

    // The host turns a dead compositor into a quit request, and renderers fail in various ways;
    // report either as the one real cause.
    #[cfg(target_os = "linux")]
    let result = if frame_desktop_host::compositor_connection_lost() {
        Err("lost connection to the compositor".to_owned())
    } else {
        result
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            #[cfg(target_os = "linux")]
            linux::mute_log();
            eprintln!("Error: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn parse_u64_flag(args: &[String], flag: &str, default_val: u64) -> u64 {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag
            && let Some(val) = iter.next()
            && let Ok(parsed) = val.parse::<u64>()
        {
            return parsed;
        }
    }
    default_val
}

#[cfg(any(windows, target_os = "linux", test))]
pub(crate) fn parse_opt_u64_flag(args: &[String], flag: &str) -> Option<u64> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag
            && let Some(val) = iter.next()
            && let Ok(parsed) = val.parse::<u64>()
        {
            return Some(parsed);
        }
    }
    None
}

pub(crate) fn parse_str_flag<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == flag
            && let Some(val) = iter.next()
        {
            return Some(val.as_str());
        }
    }
    None
}

pub(crate) fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn install_ctrlc_flag() -> Result<Arc<AtomicBool>, String> {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_handler = Arc::clone(&stop);
    ctrlc::set_handler(move || {
        stop_handler.store(true, Ordering::Release);
    })
    .map_err(|e| format!("failed to install Ctrl-C handler: {e}"))?;
    Ok(stop)
}

/// Formats a desktop host error for the terminal; `target` is the `--monitor` argument.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn host_error(
    err: frame_desktop_host::DesktopHostError,
    target: Option<&str>,
) -> String {
    #[cfg(target_os = "linux")]
    {
        linux::host_error(&err, target)
    }
    #[cfg(windows)]
    {
        let _ = target;
        err.to_string()
    }
}

#[cfg(windows)]
fn cmd_probe_desktop() -> Result<(), String> {
    let dpi_set = enable_per_monitor_dpi_awareness();
    println!("PerMonitorV2 DPI awareness enabled: {dpi_set}");

    let monitors = enumerate_monitors().map_err(|e| e.to_string())?;
    println!("Active monitors ({}):", monitors.len());
    for m in &monitors {
        println!(
            "  {} [primary={}] bounds=({}, {})..({}, {}) [{}x{}] dpi={}x{} ({:.0}%)",
            m.device_name,
            m.is_primary,
            m.bounds.left,
            m.bounds.top,
            m.bounds.right,
            m.bounds.bottom,
            m.bounds.width(),
            m.bounds.height(),
            m.dpi_x,
            m.dpi_y,
            m.scale_factor() * 100.0
        );
    }

    let (total_top, shell_wins) = list_top_level_shell_windows();
    println!("\nTop-level windows visible: {total_top}");
    for (hwnd, cls) in &shell_wins {
        println!("  0x{hwnd:X} {cls}");
    }

    println!("\n--- Before 0x052C ---");
    let before = inspect_desktop_hierarchy().map_err(|e| e.to_string())?;
    print!("{before}");

    println!("\n--- After probe_and_prepare_desktop() ---");
    let target = probe_and_prepare_desktop().map_err(|e| e.to_string())?;
    println!("Selected embedding mode: {:?}", target.mode);
    println!("Target parent HWND: 0x{:X}", target.parent_hwnd.0 as isize);
    println!(
        "Target insert_after HWND: {:?}",
        target
            .insert_after_hwnd
            .map(|h| format!("0x{:X}", h.0 as isize))
    );
    print!("{}", target.snapshot);
    Ok(())
}

#[cfg(windows)]
fn cmd_test_gdi_embed(seconds: u64) -> Result<(), String> {
    let _ = enable_per_monitor_dpi_awareness();
    let monitors = enumerate_monitors().map_err(|e| e.to_string())?;
    let target = probe_and_prepare_desktop().map_err(|e| e.to_string())?;

    println!(
        "Embedding {} GDI test window(s) via {:?} for {seconds}s...",
        monitors.len(),
        target.mode
    );

    let mut windows = Vec::with_capacity(monitors.len());
    for (idx, mon) in monitors.into_iter().enumerate() {
        let win =
            WallpaperWindow::create_embedded(mon, &target, SurfaceCompositionHint::LayeredChild)
                .map_err(|e| e.to_string())?;
        let r = if idx % 2 == 0 { 32 } else { 20 };
        let g = if idx % 2 == 0 { 110 } else { 150 };
        let b = if idx % 2 == 0 { 180 } else { 110 };
        win.fill_solid_gdi(r, g, b).map_err(|e| e.to_string())?;

        let state = win.inspect_live_state();
        println!(
            "  Monitor {} -> HWND=0x{:X} parent={:?} prev_z={:?} screen_rect={:?} local_rect={:?}",
            win.monitor().device_name,
            state.hwnd,
            state.parent.map(|h| format!("0x{h:X}")),
            state.prev_in_z_order.map(|h| format!("0x{h:X}")),
            state.screen_rect,
            win.local_rect(),
        );
        windows.push(win);
    }

    thread::sleep(Duration::from_secs(seconds));
    drop(windows);
    refresh_desktop_surface(target.parent_hwnd);
    println!("Cleaned up embedded GDI windows and refreshed desktop surface.");
    Ok(())
}

#[cfg(windows)]
fn cmd_bench_wgpu_24h2() -> Result<(), String> {
    let _ = enable_per_monitor_dpi_awareness();
    let bounds = PixelRect::new(0, 0, 1280, 720);
    let synthetic = Synthetic24h2Host::create(bounds).map_err(|e| e.to_string())?;
    let target = synthetic.as_embed_target();

    let cases = [
        (
            "A: DX12 DxgiFromVisual (DirectComposition) + DirectCompositionChild (WS_EX_NOREDIRECTIONBITMAP)",
            GraphicsBackendPreference::Dx12,
            Dx12PresentationMode::DirectCompositionVisual,
            SurfaceCompositionHint::DirectCompositionChild,
        ),
        (
            "B: DX12 DxgiFromVisual (DirectComposition) + LayeredChild (WS_EX_LAYERED)",
            GraphicsBackendPreference::Dx12,
            Dx12PresentationMode::DirectCompositionVisual,
            SurfaceCompositionHint::LayeredChild,
        ),
        (
            "C: DX12 DxgiFromHwnd + LayeredChild (WS_EX_LAYERED)",
            GraphicsBackendPreference::Dx12,
            Dx12PresentationMode::HwndSwapchain,
            SurfaceCompositionHint::LayeredChild,
        ),
        (
            "D: DX12 DxgiFromHwnd + DirectCompositionChild (WS_EX_NOREDIRECTIONBITMAP)",
            GraphicsBackendPreference::Dx12,
            Dx12PresentationMode::HwndSwapchain,
            SurfaceCompositionHint::DirectCompositionChild,
        ),
        (
            "E: Vulkan + LayeredChild (WS_EX_LAYERED)",
            GraphicsBackendPreference::Vulkan,
            Dx12PresentationMode::HwndSwapchain,
            SurfaceCompositionHint::LayeredChild,
        ),
    ];

    println!("=== Windows 11 24H2 Swapchain x Child-Style Empirical Matrix ===");
    println!(
        "Synthetic 24H2 parent=0x{:X} (WS_EX_NOREDIRECTIONBITMAP), overlay=0x{:X} (WS_EX_LAYERED)\n",
        synthetic.parent_hwnd_isize(),
        synthetic.overlay_hwnd_isize()
    );

    for (label, backend, pres_mode, comp_hint) in cases {
        println!("[{label}]");
        let mon = MonitorInfo {
            device_name: "SYNTHETIC_DISPLAY1".to_string(),
            handle: 1,
            bounds,
            work_area: bounds,
            dpi_x: 96,
            dpi_y: 96,
            is_primary: true,
        };
        let win = match WallpaperWindow::create_embedded(mon, &target, comp_hint) {
            Ok(w) => w,
            Err(err) => {
                println!("  FAIL create_embedded: {err}\n");
                continue;
            }
        };
        let live = win.inspect_live_state();
        let z_ok = live.parent == Some(synthetic.parent_hwnd_isize())
            && live.prev_in_z_order == Some(synthetic.overlay_hwnd_isize());
        println!(
            "  Embed Z-order behind overlay: {z_ok} (parent={:?}, prev_z={:?})",
            live.parent.map(|h| format!("0x{h:X}")),
            live.prev_in_z_order.map(|h| format!("0x{h:X}")),
        );

        let cfg = GpuContextConfig {
            backend,
            dx12_presentation: pres_mode,
            power_profile: GpuPowerProfile::LowPower,
            allow_software_fallback: true,
        };
        let instance = GpuContext::create_instance(cfg);
        // SAFETY: `mon_surface` is explicitly dropped before `win` at the end of this iteration.
        let raw_surface = match unsafe { GpuContext::create_surface_for_window(&instance, &win) } {
            Ok(s) => s,
            Err(err) => {
                println!("  FAIL create_surface: {err}\n");
                continue;
            }
        };
        let gpu = match GpuContext::new(instance, Some(&raw_surface), cfg) {
            Ok(g) => g,
            Err(err) => {
                println!("  FAIL GpuContext::new: {err}\n");
                drop(raw_surface);
                continue;
            }
        };
        let summary = gpu.summary();
        println!(
            "  Adapter: {} ({:?}, {:?})",
            summary.name, summary.backend, summary.device_type
        );

        let config_preview = match gpu.build_surface_config(&raw_surface, 1280, 720) {
            Ok(c) => c,
            Err(err) => {
                println!("  FAIL build_surface_config: {err}\n");
                drop(raw_surface);
                continue;
            }
        };
        let pipeline = AnimatedColorPipeline::new(gpu.device(), config_preview.format);
        let mut mon_surface = match MonitorSurface::new(
            &gpu,
            &pipeline,
            frame_render::WallpaperTarget::Native(raw_surface),
            1280,
            720,
            0,
        ) {
            Ok(s) => s,
            Err(err) => {
                println!("  FAIL MonitorSurface::new: {err}\n");
                continue;
            }
        };

        let frames = 30usize;
        let t0 = Instant::now();
        let mut render_ok = true;
        for i in 0..frames {
            if let Err(err) = mon_surface.render_animated_frame(
                &gpu,
                &pipeline,
                i as f32 * 0.016,
                Some((0.5, 0.5)),
            ) {
                println!("  FAIL render frame {i}: {err}");
                render_ok = false;
                break;
            }
        }
        let elapsed = t0.elapsed();

        mon_surface
            .resize(&gpu, 1920, 1080)
            .map_err(|e| e.to_string())?;
        let resize_ok = mon_surface
            .render_animated_frame(&gpu, &pipeline, 1.0, Some((0.25, 0.75)))
            .is_ok();

        println!(
            "  Result: render_ok={render_ok}, resize_ok={resize_ok}, device_lost={}, avg_frame={:.2} ms (format={:?})\n",
            gpu.is_device_lost(),
            elapsed.as_secs_f64() * 1000.0 / frames as f64,
            mon_surface.format()
        );

        drop(mon_surface);
        drop(pipeline);
        drop(gpu);
        drop(win);
    }

    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
unsafe fn wallpaper_target(
    instance: &frame_render::Instance,
    window: &frame_desktop_host::WallpaperWindow,
) -> frame_render::Result<frame_render::WallpaperTarget> {
    #[cfg(target_os = "linux")]
    if let Some(target) = window.plasma_shm_target() {
        return Ok(frame_render::WallpaperTarget::Plasma(target));
    }
    // SAFETY: As required by this function, the host outlives the surface.
    unsafe { GpuContext::create_surface_for_window(instance, window) }
        .map(frame_render::WallpaperTarget::Native)
}

#[cfg(any(windows, target_os = "linux"))]
struct RenderBundle {
    gpu: GpuContext,
    pipeline: AnimatedColorPipeline,
    surfaces: HashMap<String, MonitorSurface>,
}

#[cfg(any(windows, target_os = "linux"))]
impl RenderBundle {
    fn build(host: &DesktopHost, gpu_cfg: GpuContextConfig) -> Result<Self, String> {
        let windows = host.windows();
        let first_win = windows
            .first()
            .ok_or_else(|| "DesktopHost has no monitor windows".to_string())?;

        let instance = GpuContext::create_instance(gpu_cfg);
        // SAFETY: `RenderBundle` is always dropped before `DesktopHost` (and cleared on hotplug
        // before removed windows are dropped).
        let first_surface =
            unsafe { crate::wallpaper_target(&instance, first_win) }.map_err(|e| e.to_string())?;
        let gpu = GpuContext::new(instance, first_surface.compatible_surface(), gpu_cfg)
            .map_err(|e| e.to_string())?;
        let format = first_surface
            .color_format(
                &gpu,
                first_win.monitor().bounds.width(),
                first_win.monitor().bounds.height(),
            )
            .map_err(|e| e.to_string())?;
        let pipeline = AnimatedColorPipeline::new(gpu.device(), format);

        let mut surfaces = HashMap::with_capacity(windows.len());
        let first_ms = MonitorSurface::new(
            &gpu,
            &pipeline,
            first_surface,
            first_win.monitor().bounds.width(),
            first_win.monitor().bounds.height(),
            0,
        )
        .map_err(|e| e.to_string())?;
        surfaces.insert(first_win.monitor().device_name.clone(), first_ms);

        for (idx, win) in windows.iter().enumerate().skip(1) {
            // SAFETY: `surfaces` is strictly dropped before `host` drops its windows.
            let surf = unsafe { crate::wallpaper_target(gpu.instance(), win) }
                .map_err(|e| e.to_string())?;
            let ms = MonitorSurface::new(
                &gpu,
                &pipeline,
                surf,
                win.monitor().bounds.width(),
                win.monitor().bounds.height(),
                idx,
            )
            .map_err(|e| e.to_string())?;
            surfaces.insert(win.monitor().device_name.clone(), ms);
        }

        Ok(Self {
            gpu,
            pipeline,
            surfaces,
        })
    }

    fn sync_with_host(&mut self, host: &DesktopHost) -> Result<(), String> {
        let active_names: HashMap<&str, (usize, &WallpaperWindow)> = host
            .windows()
            .iter()
            .enumerate()
            .map(|(i, w)| (w.monitor().device_name.as_str(), (i, w)))
            .collect();

        self.surfaces
            .retain(|name, _| active_names.contains_key(name.as_str()));

        for (name, (idx, win)) in active_names {
            let w = win.monitor().bounds.width();
            let h = win.monitor().bounds.height();
            if let Some(ms) = self.surfaces.get_mut(name) {
                ms.resize(&self.gpu, w, h).map_err(|e| e.to_string())?;
            } else {
                // SAFETY: `self.surfaces` is cleared before `host` drops windows.
                let surf = unsafe { crate::wallpaper_target(self.gpu.instance(), win) }
                    .map_err(|e| e.to_string())?;
                let ms = MonitorSurface::new(&self.gpu, &self.pipeline, surf, w, h, idx)
                    .map_err(|e| e.to_string())?;
                self.surfaces.insert(name.to_string(), ms);
            }
        }
        Ok(())
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn cmd_run_color(args: &[String]) -> Result<(), String> {
    let fps = parse_u64_flag(args, "--fps", 30).clamp(1, 240);
    let max_seconds = parse_opt_u64_flag(args, "--seconds");
    let synthetic = has_flag(args, "--synthetic");

    let dx12_presentation = match parse_str_flag(args, "--presentation").unwrap_or("visual") {
        "visual" => Dx12PresentationMode::DirectCompositionVisual,
        "hwnd" => Dx12PresentationMode::HwndSwapchain,
        other => {
            return Err(format!(
                "invalid --presentation `{other}` (use visual|hwnd)"
            ));
        }
    };
    let composition_hint = match parse_str_flag(args, "--child-style").unwrap_or("dcomp") {
        "dcomp" => SurfaceCompositionHint::DirectCompositionChild,
        "layered" => SurfaceCompositionHint::LayeredChild,
        other => {
            return Err(format!(
                "invalid --child-style `{other}` (use dcomp|layered)"
            ));
        }
    };
    let fullscreen_scope = match parse_str_flag(args, "--pause-mode").unwrap_or("per-monitor") {
        "per-monitor" => FullscreenPauseScope::PerMonitor,
        "all" => FullscreenPauseScope::AllMonitors,
        other => {
            return Err(format!(
                "invalid --pause-mode `{other}` (use per-monitor|all)"
            ));
        }
    };

    let pause_policy = if has_flag(args, "--no-pause") || synthetic {
        PausePolicy::disabled()
    } else {
        PausePolicy {
            fullscreen_scope,
            ..PausePolicy::default()
        }
    };

    let stop = install_ctrlc_flag()?;

    let host_cfg = DesktopHostConfig {
        composition_hint,
        pause_policy,
        enable_raw_mouse_input: cfg!(windows),
        synthetic_host: synthetic,
        target_monitor: parse_str_flag(args, "--monitor").map(str::to_string),
        ..DesktopHostConfig::default()
    };
    let mut host =
        DesktopHost::new(host_cfg).map_err(|e| host_error(e, parse_str_flag(args, "--monitor")))?;

    let gpu_cfg = GpuContextConfig {
        #[cfg(windows)]
        backend: GraphicsBackendPreference::Dx12,
        #[cfg(not(windows))]
        backend: GraphicsBackendPreference::Vulkan,
        dx12_presentation,
        power_profile: GpuPowerProfile::LowPower,
        allow_software_fallback: true,
    };
    let mut bundle = RenderBundle::build(&host, gpu_cfg)?;

    println!(
        "frame-rust Phase 1 animated wallpaper running ({} monitor(s), mode={:?}, adapter={} [{:?}], target={} FPS, initial_pause={:?}). Press Ctrl-C to stop.",
        host.windows().len(),
        host.embed_target().mode,
        bundle.gpu.summary().name,
        bundle.gpu.summary().device_type,
        fps,
        host.pause_states(),
    );

    let frame_interval = Duration::from_secs_f64(1.0 / fps as f64);
    let pause_poll_interval = Duration::from_millis(500);
    let start = Instant::now();
    let mut last_pause_check = Instant::now();
    let mut rendered_frames: u64 = 0;
    let mut unpainted = unpainted_monitors(&host);
    let mut stalls = present_stall::PresentStalls::default();

    while !stop.load(Ordering::Acquire) {
        if let Some(secs) = max_seconds
            && start.elapsed() >= Duration::from_secs(secs)
        {
            break;
        }

        let frame_start = Instant::now();
        let check_pause = last_pause_check.elapsed() >= pause_poll_interval;
        if check_pause {
            last_pause_check = frame_start;
        }

        let events = host.poll_events(check_pause).map_err(|e| e.to_string())?;
        if events.quit_requested {
            break;
        }

        if !events.topology_diff.is_empty() || events.explorer_reattached {
            for lost in &events.topology_diff.removed {
                bundle.surfaces.remove(lost);
            }
            bundle.sync_with_host(&host)?;
            unpainted = unpainted_monitors(&host);
            owe_new_windows_a_frame(&mut unpainted, &events.topology_diff);
        }

        if bundle.gpu.is_device_lost() {
            println!("GPU device lost detected; recreating GPU context and swapchains...");
            drop(bundle);
            bundle = RenderBundle::build(&host, gpu_cfg)?;
        }

        if events.all_monitors_paused() && unpainted.is_empty() {
            // Zero GPU submission and kernel-level sleep when every monitor is paused.
            host.wait_for_events(250);
            continue;
        }

        let elapsed_sec = start.elapsed().as_secs_f32();
        #[cfg(target_os = "linux")]
        let cursor = host.sample_cursor_now().cloned();
        #[cfg(windows)]
        let cursor = host.last_cursor().cloned();

        for win in host.windows() {
            let name = &win.monitor().device_name;
            let paused = events.pause_states.get(name).is_some_and(|r| r.is_paused());
            if paused && !unpainted.contains(name) {
                continue;
            }
            let cursor_norm = cursor.as_ref().and_then(|c| {
                if c.monitor_device == *name {
                    Some(c.normalized_xy)
                } else {
                    None
                }
            });
            if let Some(surface) = bundle.surfaces.get(name) {
                let outcome = surface.render_animated_frame(
                    &bundle.gpu,
                    &bundle.pipeline,
                    elapsed_sec,
                    cursor_norm,
                );
                stalls.observe(name, &outcome);
                match outcome {
                    Ok(()) => {
                        unpainted.remove(name);
                    }
                    Err(err) => eprintln!("Render warning on {name}: {err}"),
                }
            }
        }
        if stalls.recover(&mut host, |name| {
            bundle.surfaces.remove(name);
        })? {
            bundle.sync_with_host(&host)?;
            unpainted = unpainted_monitors(&host);
        }
        rendered_frames += 1;

        let spent = frame_start.elapsed();
        if let Some(remaining) = frame_interval.checked_sub(spent) {
            let wait_ms = remaining.as_millis().min(u128::from(u32::MAX)) as u32;
            if wait_ms > 0 {
                host.wait_for_events(wait_ms);
            }
        }
    }

    // Strict drop ordering: GPU surfaces MUST drop before DesktopHost destroys HWNDs!
    drop(bundle);
    drop(host);
    println!(
        "Stopped cleanly after {:.2}s ({rendered_frames} frame ticks). Desktop surface restored.",
        start.elapsed().as_secs_f32()
    );
    Ok(())
}

/// Starts the "mute when another app plays audio" monitor, exempting apps the user gave a
/// `Keep Running` rule.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn start_other_audio_monitor() -> frame_audio::OtherAudioMonitor {
    let settings =
        frame_scene::AppSettings::load_or_default(&frame_scene::AppSettings::default_path())
            .unwrap_or_default();
    let exempt = settings
        .app_rules
        .into_iter()
        .filter(|r| r.action == frame_scene::AppRuleAction::KeepRunning)
        .map(|r| r.exe_name)
        .collect();
    frame_audio::OtherAudioMonitor::start_ignoring(exempt)
}

/// Monitors owed one frame even while paused: all of them at the start and after every monitor
/// change, because a new or resized Wayland surface shows nothing (or a stale picture) until it
/// is painted. Always empty on Windows, where the runners behave as before.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn unpainted_monitors(host: &DesktopHost) -> std::collections::HashSet<String> {
    if !cfg!(target_os = "linux") {
        return std::collections::HashSet::new();
    }
    host.windows()
        .iter()
        .map(|w| w.monitor().device_name.clone())
        .collect()
}

/// How long a changed display is given to be drawn again before its memory is given back.
#[cfg(any(windows, target_os = "linux"))]
const DISPLAY_SETTLES: Duration = Duration::from_secs(4);

/// Called on every turn of a wallpaper's loop with whether the displays just changed, as they do
/// when a game takes the screen over. Drawing the wallpaper again pages back in what a pause had
/// given back, so a little later it is given back once more (#199).
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn trim_after_display_change(changed: bool) {
    thread_local!(static CHANGED_AT: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) });
    let mut changed_at = CHANGED_AT.get();
    if trim_is_due(changed, Instant::now(), &mut changed_at) {
        frame_desktop_host::trim_process_working_set();
    }
    CHANGED_AT.set(changed_at);
}

/// Whether it is time for that, keeping in `changed_at` when the last change still to be
/// answered was. A further change starts the wait again.
#[cfg(any(windows, target_os = "linux"))]
fn trim_is_due(changed: bool, now: Instant, changed_at: &mut Option<Instant>) -> bool {
    if changed {
        *changed_at = Some(now);
    }
    let due = changed_at.is_some_and(|at| now.duration_since(at) >= DISPLAY_SETTLES);
    if due {
        *changed_at = None;
    }
    due
}

/// A window made while the wallpaper runs shows nothing until it is painted, paused or not.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn owe_new_windows_a_frame(
    unpainted: &mut std::collections::HashSet<String>,
    diff: &frame_desktop_host::MonitorTopologyDiff,
) {
    unpainted.extend(diff.added.iter().map(|m| m.device_name.clone()));
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn build_pause_policy(
    settings: &frame_scene::AppSettings,
    fullscreen_scope: FullscreenPauseScope,
) -> PausePolicy {
    let app_rules = settings
        .app_rules
        .iter()
        .map(|r| AppPauseRule {
            exe_name: r.exe_name.clone(),
            behavior: match r.action {
                frame_scene::AppRuleAction::Pause => AppRuleBehavior::Pause,
                frame_scene::AppRuleAction::KeepRunning => AppRuleBehavior::KeepRunning,
                frame_scene::AppRuleAction::Mute => AppRuleBehavior::Mute,
            },
        })
        .collect();
    PausePolicy {
        pause_on_fullscreen: settings.pause_on_fullscreen,
        pause_on_maximized: settings.pause_on_maximized,
        pause_on_focus: settings.pause_on_focus,
        pause_on_battery_saver: settings.pause_on_battery_saver,
        pause_on_energy_saver: settings.pause_on_energy_saver,
        pause_on_battery: settings.pause_on_battery,
        mute_on_fullscreen: settings.mute_on_fullscreen,
        mute_on_maximized: settings.mute_on_maximized,
        fullscreen_scope: if settings.pause_all_displays {
            FullscreenPauseScope::AllMonitors
        } else {
            fullscreen_scope
        },
        app_rules,
        ..PausePolicy::default()
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn resolve_video_input(raw_path: &str) -> Result<(PathBuf, Option<String>), String> {
    let path = Path::new(raw_path);
    if path.is_dir() {
        let project = WallpaperProject::load_or_infer_from_dir(path).ok_or_else(|| {
            format!(
                "no video or image file found in `{}` (and project.json is missing/unreadable)",
                path.display()
            )
        })?;
        let media_path = project
            .resolve_entry_path(path)
            .ok()
            .filter(|p| p.is_file())
            .or_else(|| {
                std::fs::read_dir(path)
                    .ok()?
                    .flatten()
                    .map(|e| e.path())
                    .find(|p| {
                        p.is_file()
                            && !p
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| n.to_ascii_lowercase().starts_with("preview."))
                            && p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                                matches!(
                                    ext.to_ascii_lowercase().as_str(),
                                    "mp4"
                                        | "webm"
                                        | "mkv"
                                        | "mov"
                                        | "avi"
                                        | "m4v"
                                        | "wmv"
                                        | "gif"
                                        | "png"
                                        | "jpg"
                                        | "jpeg"
                                        | "webp"
                                )
                            })
                    })
            })
            .ok_or_else(|| {
                format!(
                    "video entry `{}` not found inside `{}`",
                    project.file,
                    path.display()
                )
            })?;
        Ok((media_path, Some(project.title)))
    } else {
        Ok((path.to_path_buf(), None))
    }
}

// Linux always uses the libmpv render API on EGL; only the decoder preference varies.
#[cfg(target_os = "linux")]
fn linux_video_backend_label(backend: MpvRenderBackend) -> &'static str {
    match backend {
        MpvRenderBackend::SoftwareFallback => "libmpv/EGL (hwdec=no)",
        _ => "libmpv/EGL (hardware decoding)",
    }
}

#[cfg(any(windows, target_os = "linux"))]
/// `frame-tools icon-guard --pid <ui> --marker <file>`: shows what was hidden again if the app
/// that hid them exits while its marker file is still there (#113).
#[cfg(windows)]
fn cmd_icon_guard(args: &[String]) -> Result<(), String> {
    let pid = parse_opt_u64_flag(args, "--pid")
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or_else(|| "missing --pid for `icon-guard`".to_string())?;
    let marker = parse_str_flag(args, "--marker")
        .map(Path::new)
        .ok_or_else(|| "missing --marker for `icon-guard`".to_string())?;
    frame_desktop_host::icons::wait_for_process_exit(pid);
    frame_desktop_host::icons::undo_marker(marker);
    Ok(())
}

/// Shrinks videos that are far larger than where they are shown (#126). `shared` is the size of
/// the one picture a single decode Clone shows everywhere.
#[cfg(windows)]
fn fit_players(
    host: &DesktopHost,
    players: &HashMap<String, VideoPlayer>,
    shared: Option<(u32, u32)>,
) {
    for win in host.windows() {
        let monitor = win.monitor();
        if let Some(player) = players.get(&monitor.device_name) {
            let (width, height) =
                shared.unwrap_or_else(|| (monitor.bounds.width(), monitor.bounds.height()));
            player.fit_to_display(width, height);
        }
    }
}

fn cmd_run_video(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .ok_or_else(|| "missing <video-or-project-dir> argument for `run-video`".to_string())?;
    let input_path = Path::new(input);
    if frame_scene::is_stream_wallpaper_dir(input_path)
        || input_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(frame_scene::STREAM_MANIFEST_FILE))
    {
        return stream::cmd_run_stream(args);
    }
    let flag_args = &args[1..];

    let (media_path, project_title) = resolve_video_input(input)?;
    if !media_path.is_file() {
        return Err(format!(
            "video media file not found: `{}`",
            media_path.display()
        ));
    }

    let scale_str = parse_str_flag(flag_args, "--scale").unwrap_or("fill");
    let scale_mode = VideoScaleMode::parse(scale_str)
        .ok_or_else(|| format!("invalid --scale `{scale_str}` (use fill|fit|stretch|center)"))?;

    #[cfg(target_os = "linux")]
    if linux::is_animated_webp(&media_path) {
        let page = linux::animated_webp_page(&media_path, scale_str)?;
        let mut web_args = vec![page.to_string_lossy().into_owned()];
        web_args.extend_from_slice(flag_args);
        return phase3::cmd_run_web(&web_args);
    }

    let backend_str = parse_str_flag(flag_args, "--backend").unwrap_or("auto");
    let backend = MpvRenderBackend::parse(backend_str).ok_or_else(|| {
        format!(
            "invalid --backend `{backend_str}` (use gpu-next-zero-copy|gpu-next-copy|gpu-d3d11|software)"
        )
    })?;

    let volume = parse_str_flag(flag_args, "--volume")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(50.0);
    let speed = parse_str_flag(flag_args, "--speed")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(1.0);
    let mut muted = !has_flag(flag_args, "--unmute");
    let mpv_dll = parse_str_flag(flag_args, "--mpv-dll").map(Path::new);
    let d3d11_adapter = parse_str_flag(flag_args, "--adapter").map(str::to_string);
    let max_seconds = parse_opt_u64_flag(flag_args, "--seconds");
    let synthetic = has_flag(flag_args, "--synthetic");

    let composition_hint = match parse_str_flag(flag_args, "--child-style").unwrap_or("dcomp") {
        "dcomp" => SurfaceCompositionHint::DirectCompositionChild,
        "layered" => SurfaceCompositionHint::LayeredChild,
        other => {
            return Err(format!(
                "invalid --child-style `{other}` (use dcomp|layered)"
            ));
        }
    };
    let fullscreen_scope = match parse_str_flag(flag_args, "--pause-mode").unwrap_or("per-monitor")
    {
        "per-monitor" => FullscreenPauseScope::PerMonitor,
        "all" => FullscreenPauseScope::AllMonitors,
        other => {
            return Err(format!(
                "invalid --pause-mode `{other}` (use per-monitor|all)"
            ));
        }
    };
    let saved_settings =
        frame_scene::AppSettings::load_or_default(&frame_scene::AppSettings::default_path())
            .unwrap_or_default();
    let display_ov = saved_settings.display_override_for_path(Path::new(input));
    // Without a pin libmpv takes the default adapter, often the discrete GPU (#114).
    #[cfg(windows)]
    let d3d11_adapter = d3d11_adapter.or_else(|| {
        let high_perf = has_flag(flag_args, "--high-perf") || saved_settings.high_perf_gpu;
        frame_render::adapter::video_adapter_name(high_perf)
    });
    // Only WebView2 takes a CSS filter / transform. libmpv gets the same settings as its own properties.
    #[cfg(windows)]
    let css_filter = display_ov.to_css_filter();
    #[cfg(windows)]
    let css_transform = display_ov.to_css_transform();
    let pause_policy = if has_flag(flag_args, "--no-pause") || synthetic {
        PausePolicy::disabled()
    } else {
        build_pause_policy(&saved_settings, fullscreen_scope)
    };
    let follows_sound_rules = !muted && !synthetic;

    #[cfg(windows)]
    let force_builtin_media = has_flag(flag_args, "--builtin-media");
    #[cfg(windows)]
    let mpv_lib = if force_builtin_media || frame_web::is_image_media_path(&media_path) {
        None
    } else {
        MpvLibrary::load(mpv_dll)
            .inspect_err(|e| {
                if frame_desktop_host::system::vulkan_is_outdated() {
                    eprintln!(
                        "vulkan-1.dll is missing or too old for the video library; update the graphics driver"
                    );
                }
                eprintln!("video library unavailable, using the built-in player: {e}");
            })
            .ok()
    };
    let ready_event = parse_str_flag(flag_args, "--ready-event").map(str::to_string);
    let span_all = has_flag(flag_args, "--span");
    #[cfg(windows)]
    let Some(mpv_lib) = mpv_lib else {
        return run_media_with_builtin_webview(
            &media_path,
            project_title.as_deref(),
            scale_mode,
            muted,
            volume,
            speed,
            css_filter,
            css_transform,
            (display_ov.position_x, display_ov.position_y),
            composition_hint,
            pause_policy,
            &saved_settings,
            follows_sound_rules,
            synthetic,
            parse_str_flag(flag_args, "--monitor").map(str::to_string),
            span_all,
            ready_event.as_deref(),
            max_seconds,
            own_music::OwnMusic::start(flag_args, muted || synthetic),
            live_sound::LiveSound::start(flag_args),
        );
    };
    let stop = install_ctrlc_flag()?;

    // Keep `libmpv` windows visible from creation (`start_hidden: false`): `vo=gpu-next` +
    // `d3d11-flip=yes` can stall/freeze on NVIDIA drivers when attached to an initially hidden
    // embedded HWND and revealed later (#91). The UI supervisor terminates any displaced worker
    // before spawning a new `libmpv` worker so there is no overlap flash.
    let mut host = DesktopHost::new(DesktopHostConfig {
        composition_hint,
        pause_policy,
        enable_raw_mouse_input: false,
        synthetic_host: synthetic,
        target_monitor: parse_str_flag(flag_args, "--monitor").map(str::to_string),
        start_hidden: false,
        span_all_monitors: span_all,
    })
    .map_err(|e| host_error(e, parse_str_flag(flag_args, "--monitor")))?;
    let mut transition = crate::transition::Transition::show(flag_args, &host);

    let scaling_quality = if has_flag(flag_args, "--fast-scaling") {
        VideoScalingQuality::Fast
    } else if has_flag(flag_args, "--hq-scaling")
        || saved_settings.quality_preset.eq_ignore_ascii_case("ultra")
    {
        VideoScalingQuality::High
    } else {
        VideoScalingQuality::Fast
    };

    // Every player starts muted; the loop unmutes the one that carries the sound.
    let mut player_cfg = VideoPlayerConfig {
        backend,
        scale_mode,
        scaling_quality,
        muted: true,
        volume,
        speed,
        brightness: ((display_ov.brightness - 1.0) * 100.0) as f64,
        contrast: ((display_ov.contrast - 1.0) * 100.0) as f64,
        saturation: ((display_ov.saturation - 1.0) * 100.0) as f64,
        hue: (display_ov.hue / 1.8) as f64,
        gamma: ((display_ov.gamma - 1.0) * 100.0) as f64,
        flip_x: display_ov.flip_x,
        flip_y: display_ov.flip_y,
        position: (display_ov.position_x, display_ov.position_y),
        zoom: display_ov.zoom,
        // A video that is to play once must be able to reach its end.
        loop_file: display_ov.stop_after != Some(0),
        d3d11_adapter,
        ..VideoPlayerConfig::default()
    };

    #[cfg(windows)]
    eprintln!(
        "match windows wallpaper={} lock screen={}",
        saved_settings.sync_windows_wallpaper, saved_settings.sync_windows_lockscreen
    );

    // A picture that never changes needs no player in memory.
    #[cfg(target_os = "linux")]
    if mpv_dll.is_none()
        && still_picture::suits(&media_path, &player_cfg)
        && let Some(pictures) = still_picture::Pictures::draw(&host, &media_path, scale_str)
    {
        let music = own_music::OwnMusic::start(flag_args, muted || synthetic);
        let session = still_picture::Session {
            stop: &stop,
            max_seconds,
            ready_event: ready_event.as_deref(),
            sound_rules: sound_rules::SoundRules::start(
                &saved_settings,
                follows_sound_rules && music.is_some(),
            ),
            music,
            muted,
            live_sound: live_sound::LiveSound::start(flag_args),
        };
        return pictures.run(&mut host, session);
    }
    // Linux has no WebView2 media path: libmpv plays videos, GIFs and all other pictures.
    #[cfg(target_os = "linux")]
    let mpv_lib = MpvLibrary::load(mpv_dll).map_err(|e| e.to_string())?;

    let mut players: HashMap<String, VideoPlayer> = HashMap::new();
    // Single-decoder sharing across compatible displays (#85) — active in both Clone mode and
    // `--all-displays` per-monitor workers so 4K video only uses one NVDEC decoder.
    #[cfg(windows)]
    let use_single_decode = !has_flag(flag_args, "--no-single-decode")
        && (has_flag(flag_args, "--single-decode") || saved_settings.single_decode_clone);
    #[cfg(windows)]
    let mut clone_show = (use_single_decode
        && !span_all
        && clone_show::can_share(
            &clone_show::display_sizes(&host),
            scale_mode == VideoScaleMode::Center,
        ))
    .then(|| clone_show::CloneShow::new(&host));
    #[cfg(windows)]
    let mut single_decode = clone_show.is_some();
    #[cfg(not(windows))]
    let single_decode = false;
    #[cfg(windows)]
    if let (Some(show), Some(win)) = (&clone_show, host.windows().first()) {
        let player = show
            .compose_player(&mpv_lib, &player_cfg)
            .map_err(|e| e.to_string())?;
        player.load_file(&media_path).map_err(|e| e.to_string())?;
        players.insert(win.monitor().device_name.clone(), player);
        println!(
            "Clone mode: one decoder for {} displays.",
            host.windows().len()
        );
    }
    // One player per display otherwise.
    for win in host.windows().iter().filter(|_| !single_decode) {
        let player =
            crate::attach_video(&mpv_lib, win, player_cfg.clone()).map_err(|e| e.to_string())?;
        #[cfg(windows)]
        {
            player.fit_to_display(win.monitor().bounds.width(), win.monitor().bounds.height());
        }
        player.load_file(&media_path).map_err(|e| e.to_string())?;
        players.insert(win.monitor().device_name.clone(), player);
    }

    let (api_maj, api_min) = mpv_lib.api_version();
    #[cfg(windows)]
    let backend_label = format!("{backend:?}");
    #[cfg(target_os = "linux")]
    let backend_label = linux_video_backend_label(backend);
    println!(
        "frame-rust Phase 2 video wallpaper running ({} monitor(s), title={:?}, media=`{}`, libmpv {}.{} from `{}`, backend={}, scale={:?}). Press Ctrl-C to stop.",
        players.len(),
        project_title.as_deref().unwrap_or("<direct file>"),
        media_path.display(),
        api_maj,
        api_min,
        mpv_lib.loaded_path().display(),
        backend_label,
        scale_mode,
    );

    // Linux windows map with their first frame (see below), so they are revealed right away.
    #[cfg(target_os = "linux")]
    if ready_event.is_some() {
        host.reveal_windows();
    }
    #[cfg(windows)]
    if let Some(ev) = ready_event.as_deref() {
        // Wait for mpv to configure its video output and decode the first frame before signaling
        // readiness so the UI only shows "Applied" once playback is live (#91/#86).
        let wait_start = Instant::now();
        while !stop.load(Ordering::Acquire) && wait_start.elapsed() < Duration::from_secs(3) {
            let _ = host.poll_events(false);
            // Before the first frame is called ready, so the change is not seen.
            fit_players(
                &host,
                &players,
                clone_show.as_ref().map(clone_show::CloneShow::size),
            );
            let mut all_ready = !players.is_empty();
            for player in players.values() {
                let _ = player.drain_events();
                if !player.is_video_ready() {
                    all_ready = false;
                }
            }
            let mut refused = false;
            if let (Some(show), Some(player)) = (clone_show.as_mut(), players.values().next()) {
                all_ready &= show.update(&host, player);
                refused = show.is_refused();
            }
            if refused {
                eprintln!("single-decode swapchain refused; falling back to per-monitor players");
                players.clear();
                clone_show = None;
                single_decode = false;
                for win in host.windows() {
                    let player = crate::attach_video(&mpv_lib, win, player_cfg.clone())
                        .map_err(|e| e.to_string())?;
                    player.fit_to_display(
                        win.monitor().bounds.width(),
                        win.monitor().bounds.height(),
                    );
                    player.load_file(&media_path).map_err(|e| e.to_string())?;
                    players.insert(win.monitor().device_name.clone(), player);
                }
                continue;
            }
            if all_ready {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        frame_desktop_host::signal_named_event(ev);
        transition.begin();
    }
    // Linux windows map with their first frame, so the ready event waits for it.
    #[cfg(target_os = "linux")]
    let mut first_frame = linux::FirstFrameGate::new(ready_event.clone(), &media_path);
    frame_desktop_host::lower_process_priority_below_normal();

    let mut sound_rules = sound_rules::SoundRules::start(&saved_settings, follows_sound_rules);
    let start = Instant::now();
    let pause_poll_interval = Duration::from_millis(500);
    let mut last_pause_check = Instant::now();
    let mut logged_stats = false;
    let mut was_all_paused = false;
    let mut trimmed_after_load = false;
    let mut audio_owner = audio_owner::AudioOwner::default();
    let mut own_music = own_music::OwnMusic::start(flag_args, muted || synthetic);
    let live_sound = live_sound::LiveSound::start(flag_args);
    #[cfg(windows)]
    let mut stall_watches: HashMap<String, stall_watch::StallWatch> = HashMap::new();
    #[cfg(windows)]
    let mut trace = stall_watch::Trace::default();
    #[cfg(windows)]
    let mut rest = video_rest::VideoRest::default();
    let mut limits: HashMap<String, play_limit::PlayLimit> = HashMap::new();
    let mut finished: std::collections::HashSet<String> = std::collections::HashSet::new();
    // The manager's replay shortcut rewinds these players; a new process would blink.
    #[cfg(windows)]
    let replay = display_ov.stop_after.and_then(|_| {
        let name = frame_desktop_host::replay_event_name(std::process::id());
        frame_desktop_host::NamedSignal::create(&name)
    });

    while !stop.load(Ordering::Acquire) {
        transition.tick();
        if let Some(secs) = max_seconds
            && start.elapsed() >= Duration::from_secs(secs)
        {
            break;
        }

        #[cfg(windows)]
        let pause_poll_interval = if rest.is_asleep() {
            Duration::from_millis(u64::from(rest.poll_ms()))
        } else {
            pause_poll_interval
        };
        let check_pause = last_pause_check.elapsed() >= pause_poll_interval;
        if check_pause {
            last_pause_check = Instant::now();
        }

        let events = host.poll_events(check_pause).map_err(|e| e.to_string())?;
        crate::trim_after_display_change(!events.topology_diff.is_empty());
        if events.quit_requested {
            break;
        }

        #[cfg(windows)]
        if let Some(show) = clone_show.as_mut()
            && !events.topology_diff.is_empty()
        {
            show.reset();
            // The one player lives on even if the display it was filed under is gone.
            if let Some(first) = host.windows().first()
                && let Some(key) = players.keys().next().cloned()
                && let Some(player) = players.remove(&key)
            {
                players.insert(first.monitor().device_name.clone(), player);
            }
        }
        if !events.topology_diff.is_empty() && !single_decode {
            for removed in &events.topology_diff.removed {
                players.remove(removed);
            }
            for updated in &events.topology_diff.updated {
                if let (Some(player), Some(win)) = (
                    players.get(&updated.device_name),
                    host.windows()
                        .iter()
                        .find(|w| w.monitor().device_name == updated.device_name),
                ) {
                    player.resize(win.monitor().bounds.width(), win.monitor().bounds.height());
                }
            }
            for added in &events.topology_diff.added {
                if let Some(win) = host
                    .windows()
                    .iter()
                    .find(|w| w.monitor().device_name == added.device_name)
                {
                    let player = crate::attach_video(&mpv_lib, win, player_cfg.clone())
                        .map_err(|e| e.to_string())?;
                    #[cfg(windows)]
                    player.fit_to_display(
                        win.monitor().bounds.width(),
                        win.monitor().bounds.height(),
                    );
                    player.load_file(&media_path).map_err(|e| e.to_string())?;
                    players.insert(added.device_name.clone(), player);
                }
            }
        }

        // One that ends on purpose keeps its player: where it stands is not only a position.
        #[cfg(windows)]
        if !single_decode && display_ov.stop_after.is_none() {
            let changed = !events.topology_diff.is_empty() || events.explorer_reattached;
            rest.tend(
                &host,
                &mut players,
                changed,
                saved_settings.pause_free_memory,
                (&mpv_lib, &player_cfg, &media_path),
            );
            if rest.is_asleep() {
                stall_watches.clear();
            }
        }

        if let Some(sound) = live_sound.take() {
            muted = sound.muted;
            set_volume(&mut players, &mut player_cfg, sound);
            if let Some(music) = own_music.as_mut() {
                music.set_volume(sound.factor());
            }
        }
        let eff_muted = muted || events.app_rule_mute || sound_rules.silenced(events.window_mute);
        #[cfg(target_os = "linux")]
        first_frame.poll(&players)?;
        let is_paused = |name: &str| {
            if single_decode {
                events.all_monitors_paused()
            } else {
                events.pause_states.get(name).is_some_and(|r| r.is_paused())
            }
        };
        let audible = audio_owner.update(
            host.windows(),
            |name| players.contains_key(name),
            |name| is_paused(name),
        );
        #[cfg(windows)]
        if replay
            .as_ref()
            .is_some_and(frame_desktop_host::NamedSignal::take)
        {
            for (name, player) in &mut players {
                let again = player
                    .set_looping(display_ov.stop_after != Some(0))
                    .and_then(|()| player.rewind());
                if let Err(err) = again {
                    eprintln!("Replay warning on {name}: {err}");
                }
            }
            limits.clear();
            finished.clear();
            stall_watches.clear();
        }
        for (name, player) in &mut players {
            let _ = player.drain_events();
            let mut should_pause = is_paused(name);
            if let Some(seconds) = display_ov.stop_after {
                let position = play_limit::Position {
                    at_end: player.eof_reached(),
                    secs: player.position_secs(),
                    length: player.duration_secs(),
                };
                match limits.entry(name.clone()).or_default().update(
                    seconds,
                    Instant::now(),
                    should_pause,
                    position,
                ) {
                    play_limit::Step::Play => {}
                    play_limit::Step::PlayToEnd => {
                        let _ = player.set_looping(false);
                    }
                    play_limit::Step::Stop => {
                        finished.insert(name.clone());
                        should_pause = true;
                    }
                }
            }
            if let Err(err) = player.set_paused(should_pause) {
                eprintln!("Pause update warning on {name}: {err}");
            }
            // Added music plays instead of the video's own sound.
            let _ = player
                .set_muted(own_music.is_some() || eff_muted || audible != Some(name.as_str()));
        }
        if let Some(music) = own_music.as_mut() {
            music.update(events.all_monitors_paused(), eff_muted);
        }

        #[cfg(windows)]
        {
            let moved = host.take_moved_behind_icons();
            if moved > 0 {
                eprintln!(
                    "t={:.1}s moved {moved} wallpaper window(s) back behind the icons",
                    start.elapsed().as_secs_f32()
                );
            }
        }
        #[cfg(windows)]
        if trace.due(start.elapsed()) {
            for (name, player) in &players {
                let stats = player.query_stats();
                eprintln!(
                    "[{name}] t={}s position={:?} pause={:?} fps={:?} dropped={:?} decoder/delayed/mistimed={:?} hwdec={:?} in_front={:?}",
                    start.elapsed().as_secs(),
                    player.position_secs(),
                    events.pause_states.get(name),
                    stats.estimated_fps,
                    stats.dropped_frames,
                    player.late_frames(),
                    stats.active_hwdec,
                    host.classes_in_front(name),
                );
            }
        }

        // A video that stops moving is built again, which pause and play did by hand (#91).
        #[cfg(windows)]
        for win in host.windows() {
            let name = &win.monitor().device_name;
            let Some(player) = players.get(name) else {
                continue;
            };
            // A video that has stopped on purpose is not a stuck one.
            let playing = !is_paused(name)
                && !finished.contains(name)
                && player.duration_secs().is_some_and(|secs| secs >= 1.0);
            let position = player.position_secs();
            let watch = stall_watches.entry(name.clone()).or_default();
            if !watch.needs_rebuild(Instant::now(), playing, position) {
                continue;
            }
            eprintln!(
                "[{name}] video stopped at {position:?} s, building the player again: {:?}",
                player.query_stats()
            );
            players.remove(name);
            let rebuilt = if let Some(show) = clone_show.as_mut() {
                show.reset();
                show.compose_player(&mpv_lib, &player_cfg)
                    .and_then(|player| player.load_file(&media_path).map(|()| player))
            } else {
                crate::attach_video(&mpv_lib, win, player_cfg.clone()).and_then(|player| {
                    player.fit_to_display(
                        win.monitor().bounds.width(),
                        win.monitor().bounds.height(),
                    );
                    player.load_file(&media_path).map(|()| player)
                })
            };
            match rebuilt {
                Ok(player) => {
                    players.insert(name.clone(), player);
                }
                Err(err) => eprintln!("[{name}] could not build the player again: {err}"),
            }
        }

        #[cfg(windows)]
        fit_players(
            &host,
            &players,
            clone_show.as_ref().map(clone_show::CloneShow::size),
        );
        #[cfg(windows)]
        {
            let mut refused = false;
            if let (Some(show), Some(player)) = (clone_show.as_mut(), players.values().next()) {
                let _ = show.update(&host, player);
                refused = show.is_refused();
            }
            if refused {
                eprintln!("single-decode swapchain refused; falling back to per-monitor players");
                players.clear();
                clone_show = None;
                single_decode = false;
                for win in host.windows() {
                    let player = crate::attach_video(&mpv_lib, win, player_cfg.clone())
                        .map_err(|e| e.to_string())?;
                    player.fit_to_display(
                        win.monitor().bounds.width(),
                        win.monitor().bounds.height(),
                    );
                    player.load_file(&media_path).map_err(|e| e.to_string())?;
                    players.insert(win.monitor().device_name.clone(), player);
                }
            }
        }

        if !logged_stats && start.elapsed() >= Duration::from_millis(1200) {
            logged_stats = true;
            for (name, player) in &players {
                let st = player.query_stats();
                println!(
                    "  [{name}] vo={:?} hwdec={:?} size={:?}x{:?} fps={:?} dropped={:?}",
                    st.active_vo,
                    st.active_hwdec,
                    st.video_width,
                    st.video_height,
                    st.estimated_fps,
                    st.dropped_frames,
                );
            }
        }

        // Once the player is up, pages only loading used are given back, as the other workers
        // do (#126).
        if !trimmed_after_load && start.elapsed() >= Duration::from_secs(4) {
            trimmed_after_load = true;
            frame_desktop_host::trim_process_working_set();
        }
        if events.all_monitors_paused() {
            if !was_all_paused {
                was_all_paused = true;
                frame_desktop_host::trim_process_working_set();
            }
        } else {
            was_all_paused = false;
        }

        // Video decoding/presentation runs on mpv's own GPU thread; host thread sleeps
        // cleanly in the OS kernel with ~0.0% CPU usage!
        #[cfg(windows)]
        host.wait_for_events(rest.poll_ms());
        #[cfg(target_os = "linux")]
        host.wait_for_events(if first_frame.pending() { 20 } else { 500 });
    }

    sound_rules.stop();
    // Strict drop ordering: tear down mpv players BEFORE destroying HWNDs!
    drop(players);
    drop(host);
    println!(
        "Stopped video wallpaper cleanly after {:.2}s. Desktop surface restored.",
        start.elapsed().as_secs_f32()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[cfg(windows)]
fn run_media_with_builtin_webview(
    media_path: &Path,
    project_title: Option<&str>,
    scale_mode: VideoScaleMode,
    mut muted: bool,
    volume: f64,
    speed: f64,
    css_filter: Option<String>,
    css_transform: Option<String>,
    position: (f32, f32),
    composition_hint: SurfaceCompositionHint,
    pause_policy: PausePolicy,
    settings: &frame_scene::AppSettings,
    follows_sound_rules: bool,
    synthetic: bool,
    target_monitor: Option<String>,
    span_all_monitors: bool,
    ready_event: Option<&str>,
    max_seconds: Option<u64>,
    mut own_music: Option<own_music::OwnMusic>,
    live_sound: live_sound::LiveSound,
) -> Result<(), String> {
    let _ = enable_per_monitor_dpi_awareness();
    let stop = install_ctrlc_flag()?;
    let mut host = DesktopHost::new(DesktopHostConfig {
        composition_hint,
        pause_policy,
        enable_raw_mouse_input: false,
        synthetic_host: synthetic,
        target_monitor,
        start_hidden: ready_event.is_some(),
        span_all_monitors,
    })
    .map_err(|e| e.to_string())?;

    let object_fit = match scale_mode {
        VideoScaleMode::Fill => "cover",
        VideoScaleMode::Fit => "contain",
        VideoScaleMode::Stretch => "fill",
        VideoScaleMode::Center => "none",
    };
    let mut vol_norm = (volume / 100.0).clamp(0.0, 1.0);
    let mut views: HashMap<String, frame_web::MediaWallpaperView> = HashMap::new();
    let mut audio_owner = audio_owner::AudioOwner::default();
    let audible = audio_owner
        .update(host.windows(), |_| true, |_| false)
        .map(str::to_string);
    for win in host.windows() {
        let cfg = frame_web::MediaWallpaperConfig {
            media_path: media_path.to_path_buf(),
            width: win.monitor().bounds.width(),
            height: win.monitor().bounds.height(),
            object_fit: object_fit.to_string(),
            position,
            muted: muted || synthetic || audible.as_deref() != Some(&win.monitor().device_name),
            volume: vol_norm,
            speed,
            css_filter: css_filter.clone(),
            css_transform: css_transform.clone(),
        };
        let view =
            frame_web::MediaWallpaperView::build_for_window(win, cfg).map_err(|e| e.to_string())?;
        #[cfg(windows)]
        if let Some(browser) = view.browser_process() {
            frame_audio::set_own_browser(browser);
        }
        views.insert(win.monitor().device_name.clone(), view);
    }

    println!(
        "frame-rust built-in zero-DLL media wallpaper running ({} monitor(s), title={:?}, media=`{}`, fit={}, mode={:?}). Press Ctrl-C to stop.",
        views.len(),
        project_title.unwrap_or("<direct file>"),
        media_path.display(),
        object_fit,
        host.embed_target().mode,
    );

    if let Some(ev) = ready_event {
        // Wait for WebView2 to load and paint the first image/GIF/video frame before revealing
        // the hidden HWND so switching/flipping never flashes an unpainted white surface.
        let wait_start = Instant::now();
        while !stop.load(Ordering::Acquire) && wait_start.elapsed() < Duration::from_millis(2000) {
            let _ = host.poll_events(false);
            if !views.is_empty() && views.values().all(frame_web::MediaWallpaperView::is_ready) {
                break;
            }
            host.wait_for_events(15);
        }
        host.reveal_windows();
        frame_desktop_host::signal_named_event(ev);
    }
    frame_desktop_host::lower_process_priority_below_normal();

    let has_sound = !frame_web::is_image_media_path(media_path) || own_music.is_some();
    let mut sound_rules =
        sound_rules::SoundRules::start(settings, follows_sound_rules && has_sound);
    let start = Instant::now();
    let pause_poll_interval = Duration::from_millis(500);
    let mut last_pause_check = Instant::now();
    let mut was_all_paused = false;
    let mut did_post_load_trim = false;

    while !stop.load(Ordering::Acquire) {
        if let Some(secs) = max_seconds
            && start.elapsed() >= Duration::from_secs(secs)
        {
            break;
        }
        let check_pause = last_pause_check.elapsed() >= pause_poll_interval;
        if check_pause {
            last_pause_check = Instant::now();
        }
        let events = host.poll_events(check_pause).map_err(|e| e.to_string())?;
        crate::trim_after_display_change(!events.topology_diff.is_empty());
        if events.quit_requested {
            break;
        }
        if let Some(sound) = live_sound.take() {
            muted = sound.muted;
            vol_norm = f64::from(sound.factor());
            for view in views.values() {
                view.set_volume(vol_norm);
            }
            if let Some(music) = own_music.as_mut() {
                music.set_volume(sound.factor());
            }
        }
        if !events.topology_diff.is_empty() {
            for removed in &events.topology_diff.removed {
                views.remove(removed);
            }
            for win in host.windows() {
                let dev = &win.monitor().device_name;
                if let Some(view) = views.get(dev) {
                    view.resize(win.monitor().bounds.width(), win.monitor().bounds.height());
                } else {
                    let cfg = frame_web::MediaWallpaperConfig {
                        media_path: media_path.to_path_buf(),
                        width: win.monitor().bounds.width(),
                        height: win.monitor().bounds.height(),
                        object_fit: object_fit.to_string(),
                        position,
                        muted: true,
                        volume: vol_norm,
                        speed,
                        css_filter: css_filter.clone(),
                        css_transform: css_transform.clone(),
                    };
                    if let Ok(view) = frame_web::MediaWallpaperView::build_for_window(win, cfg) {
                        views.insert(dev.clone(), view);
                    }
                }
            }
        }
        let eff_muted =
            muted || synthetic || events.app_rule_mute || sound_rules.silenced(events.window_mute);
        let audible = audio_owner.update(
            host.windows(),
            |name| views.contains_key(name),
            |name| events.pause_states.get(name).is_some_and(|r| r.is_paused()),
        );
        for (name, view) in &mut views {
            let should_pause = events.pause_states.get(name).is_some_and(|r| r.is_paused());
            view.set_paused(should_pause);
            view.set_muted(own_music.is_some() || eff_muted || audible != Some(name.as_str()));
        }
        if let Some(music) = own_music.as_mut() {
            music.update(events.all_monitors_paused(), eff_muted);
        }
        if !did_post_load_trim && start.elapsed() >= Duration::from_secs(4) {
            did_post_load_trim = true;
            frame_desktop_host::lower_process_tree_priority_below_normal();
            frame_desktop_host::trim_process_tree_working_sets();
        }
        if events.all_monitors_paused() {
            if !was_all_paused {
                was_all_paused = true;
                frame_desktop_host::trim_process_tree_working_sets();
            }
            host.wait_for_events(500);
        } else {
            was_all_paused = false;
            host.wait_for_events(500);
        }
    }

    sound_rules.stop();
    drop(views);
    drop(host);
    println!("Stopped built-in media wallpaper cleanly.");
    Ok(())
}

#[cfg(windows)]
fn cmd_bench_video(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .ok_or_else(|| "missing <video-or-project-dir> argument for `bench-video`".to_string())?;
    let flag_args = &args[1..];
    let (media_path, _) = resolve_video_input(input)?;
    if !media_path.is_file() {
        return Err(format!(
            "video media file not found: `{}`",
            media_path.display()
        ));
    }

    let seconds = parse_u64_flag(flag_args, "--seconds", 3);
    let mpv_dll = parse_str_flag(flag_args, "--mpv-dll").map(Path::new);
    let mpv_lib = MpvLibrary::load(mpv_dll).map_err(|e| e.to_string())?;

    let _ = enable_per_monitor_dpi_awareness();
    let bounds = PixelRect::new(0, 0, 1280, 720);
    let synthetic = Synthetic24h2Host::create(bounds).map_err(|e| e.to_string())?;
    let target = synthetic.as_embed_target();

    let cases = [
        (
            "A: gpu-next + d3d11 + d3d11va zero-copy + WS_EX_NOREDIRECTIONBITMAP",
            MpvRenderBackend::GpuNextD3d11ZeroCopy,
            SurfaceCompositionHint::DirectCompositionChild,
        ),
        (
            "B: gpu-next + d3d11 + d3d11va zero-copy + WS_EX_LAYERED",
            MpvRenderBackend::GpuNextD3d11ZeroCopy,
            SurfaceCompositionHint::LayeredChild,
        ),
        (
            "C: gpu-next + d3d11 + d3d11va copy + WS_EX_NOREDIRECTIONBITMAP",
            MpvRenderBackend::GpuNextD3d11Copy,
            SurfaceCompositionHint::DirectCompositionChild,
        ),
        (
            "D: gpu + d3d11 + d3d11va + WS_EX_NOREDIRECTIONBITMAP",
            MpvRenderBackend::GpuD3d11,
            SurfaceCompositionHint::DirectCompositionChild,
        ),
    ];

    println!("=== Phase 2 libmpv Windows 11 24H2 D3D11 Benchmark ({seconds}s/case) ===");
    println!(
        "DLL: `{}` (API {}.{}), media: `{}`\n",
        mpv_lib.loaded_path().display(),
        mpv_lib.api_version().0,
        mpv_lib.api_version().1,
        media_path.display()
    );

    for (label, backend, comp_hint) in cases {
        println!("[{label}]");
        let mon = MonitorInfo {
            device_name: "SYNTHETIC_DISPLAY1".to_string(),
            handle: 1,
            bounds,
            work_area: bounds,
            dpi_x: 96,
            dpi_y: 96,
            is_primary: true,
        };
        let win =
            WallpaperWindow::create_embedded(mon, &target, comp_hint).map_err(|e| e.to_string())?;
        let cfg = VideoPlayerConfig {
            backend,
            ..VideoPlayerConfig::default()
        };
        let player = match VideoPlayer::attach_to_hwnd(&mpv_lib, win.hwnd_isize(), cfg) {
            Ok(p) => p,
            Err(err) => {
                println!("  FAIL attach_to_hwnd: {err}\n");
                continue;
            }
        };
        if let Err(err) = player.load_file(&media_path) {
            println!("  FAIL load_file: {err}\n");
            drop(player);
            continue;
        }

        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(seconds) {
            let _ = player.drain_events();
            thread::sleep(Duration::from_millis(100));
        }

        let st = player.query_stats();
        println!(
            "  vo={:?} hwdec={:?} size={:?}x{:?} fps={:?} dropped={:?}\n",
            st.active_vo,
            st.active_hwdec,
            st.video_width,
            st.video_height,
            st.estimated_fps,
            st.dropped_frames
        );

        drop(player);
        drop(win);
    }

    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
fn cmd_probe_audio(args: &[String]) -> Result<(), String> {
    let seconds = parse_u64_flag(args, "--seconds", 2).clamp(1, 30);
    let mut cap = frame_audio::WasapiLoopbackCapture::start();
    let start = Instant::now();
    let mut max_peak = 0.0f32;
    let mut ticks = 0u32;
    #[cfg(windows)]
    println!("Probing Windows WASAPI loopback audio for {seconds}s...");
    #[cfg(target_os = "linux")]
    println!("Probing PulseAudio/PipeWire loopback audio for {seconds}s...");
    while start.elapsed() < Duration::from_secs(seconds) {
        thread::sleep(Duration::from_millis(200));
        let snap = cap.snapshot();
        max_peak = max_peak.max(snap.peak);
        let (l16, r16) = snap.downsample_16();
        let l_avg: f32 = l16.iter().sum::<f32>() / 16.0;
        let r_avg: f32 = r16.iter().sum::<f32>() / 16.0;
        ticks += 1;
        println!(
            "  [{:2}] peak={:.4}  L_avg={:.4}  R_avg={:.4}  silent={}",
            ticks,
            snap.peak,
            l_avg,
            r_avg,
            snap.is_silent()
        );
    }
    cap.stop();
    #[cfg(target_os = "linux")]
    println!("Loopback probe complete: ticks={ticks}, max_peak={max_peak:.4}");
    #[cfg(windows)]
    println!("WASAPI probe complete: ticks={ticks}, max_peak={max_peak:.4}");
    Ok(())
}

#[cfg(windows)]
fn print_help() {
    eprintln!(
        "Usage: frame-tools <command> [options]\n\n\
         Commands:\n  \
           probe-desktop               Inspect monitors & Progman/WorkerW hierarchy\n  \
           test-gdi-embed [--seconds N] Embed solid GDI window(s) behind icons for N seconds\n  \
           bench-wgpu-24h2             Benchmark DX12/DirectComposition/Vulkan swapchains on 24H2 harness\n  \
           run-color [options]         Run Phase 1 multi-monitor animated color wallpaper\n    \
             --fps N                   Target frame rate (default: 30)\n    \
             --seconds N               Auto-exit after N seconds (default: run until Ctrl-C)\n    \
             --presentation visual|hwnd DX12 swapchain mode (default: visual)\n    \
             --child-style dcomp|layered 24H2 child style (default: dcomp)\n    \
             --pause-mode per-monitor|all Fullscreen pause scope (default: per-monitor)\n    \
             --no-pause                Disable automatic pause detection\n    \
             --synthetic               Use synthetic 24H2 host window (for sandboxed testing)\n  \
           run-video <path> [options]  Run Phase 2 hardware-accelerated video wallpaper (file or WE folder)\n    \
             --scale fill|fit|stretch|center Video scaling mode (default: fill)\n    \
             --unmute                  Enable audio output (default: muted)\n    \
             --volume 0..100           Audio volume (default: 50)\n    \
             --speed 0.1..4.0          Playback rate (default: 1.0)\n    \
             --backend <mode>          gpu-next-zero-copy|gpu-next-copy|gpu-d3d11|software\n    \
             --adapter <name>          Pin mpv D3D11 adapter name (e.g. iGPU)\n    \
             --mpv-dll <path>          Explicit path to LGPL libmpv-2.dll / mpv-2.dll\n    \
             --child-style dcomp|layered 24H2 child style (default: dcomp)\n    \
             --pause-mode per-monitor|all Fullscreen pause scope (default: per-monitor)\n    \
             --seconds N               Auto-exit after N seconds\n    \
             --synthetic               Use synthetic 24H2 host window\n  \
           bench-video <path> [options] Benchmark libmpv D3D11 backends on 24H2 harness\n  \
           pkg-extract <pkg> <out-dir> Extract all files from a .pkg archive safely\n  \
           tex-to-png <in> <out-dir>   Convert .tex (file, folder, or .pkg) to PNG & audit formats\n  \
           scene-dump <in>             Dump scene.json / materials / effects & unknown-field audit\n  \
           shader-audit [we-assets]    Translate all local WE stock .vert/.frag shaders via naga\n  \
           render-scene <in> --out <p> Render a scene wallpaper off-screen to PNG (Stage S2)\n    \
             --size WxH                Output dimensions (default: 1920x1080)\n    \
             --time SEC                Scene timestamp in seconds (default: 0.0)\n    \
             --we-assets <path>        Override Steam WE assets directory\n  \
           compare <ref> <cand> [opts] Compare two PNGs (PSNR, SSIM, p99 error, --diff-out)\n  \
           run-scene <in> [options]    Run live multi-monitor scene wallpaper (Stage S2)\n    \
             --fps N                   Target FPS (default: 30)\n    \
             --seconds N               Auto-exit after N seconds\n    \
             --we-assets <path>        Override Steam WE assets directory\n    \
             --synthetic               Use synthetic 24H2 host window\n  \
           run-music [options]         Run the native Now Playing wallpaper\n    \
             --music-background-wallpaper <dir>\n    \
                                       Use a Wallpaper Engine scene behind Music\n  \
           run-web <path> [options]    Run Phase 3 WebView2 web wallpaper (WE folder or .html)\n    \
             --fps N                   Target FPS reported via applyGeneralProperties (default: 60)\n    \
             --devtools                Enable WebView2 DevTools\n    \
             --child-style dcomp|layered 24H2 child style (default: layered)\n    \
             --pause-mode per-monitor|all Fullscreen pause scope (default: per-monitor)\n    \
             --seconds N               Auto-exit after N seconds\n    \
             --synthetic               Use synthetic 24H2 host window\n  \
           test-web-shim [--seconds N] Live WebView2 + WE JS API round-trip smoke test\n  \
           list-library [options]      Discover Steam Workshop, WE default presets & custom wallpapers\n    \
             --extra-dir <path>        Scan an additional local wallpaper folder\n    \
             --type <kind>             Filter by scene|video|web|application\n  \
           show-config [--config <p>]  Print persistent %APPDATA%\\frame-rust\\settings.json\n  \
           run-app <path> [options]    Embed an Application wallpaper (.exe or WE folder) behind icons\n    \
             --seconds N               Auto-exit after N seconds\n    \
             --no-tray                 Disable system tray icon\n    \
             --synthetic               Use synthetic 24H2 host window\n  \
           run-wallpaper [query] [opt] Unified launcher by Workshop ID, title, path, or saved config\n    \
             --save                    Save wallpaper, FPS, volume, and mute to settings.json\n    \
             --fps N / --volume 0..100 / --mute / --no-tray"
    );
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn print_help() {
    eprintln!(
        "Usage: frame-tools <command> [options] (experimental Linux support)
        Headless commands:
          render-scene <in> --out <png> [--size WxH] [--time SEC] [--we-assets <path>]
          render-live2d <model3-or-dir> --out <png> [--width N] [--height N] [--time SEC]
          pkg-extract <pkg> <out-dir>
          tex-to-png <in> <out-dir>
          scene-dump <in>
          shader-audit [we-assets]
          compare <ref> <cand> [--diff-out <png>]
          list-library [--extra-dir <path>] [--type <kind>] [--we-assets <path>]
          show-config [--config <path>]
        Unsupported commands:
          probe-desktop, test-gdi-embed, bench-wgpu-24h2, run-color, run-video,
          bench-video, run-scene, run-live2d, run-web, test-web-shim, probe-audio,
          run-app, run-wallpaper"
    );
}

#[cfg(any(windows, target_os = "linux"))]
fn cmd_video_thumb(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| "usage: frame-tools video-thumb <video-path> <output-jpg>".to_string())?;
    let output = args.get(1).map(PathBuf::from).ok_or_else(|| {
        "usage: frame-tools video-thumb <video-path> <output-jpg> [--max-width N]".to_string()
    })?;
    let max_width = parse_u64_flag(&args[2..], "--max-width", 480) as u32;
    let is_png = output
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    if !input.is_file() {
        return Err(format!("video input not found: {}", input.display()));
    }

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_dir = TempDirGuard(
        std::env::temp_dir().join(format!("frame_vthumb_{}_{nanos}", std::process::id())),
    );
    std::fs::create_dir_all(&tmp_dir.0).map_err(|e| format!("failed to create temp dir: {e}"))?;

    let lib = MpvLibrary::load(None).map_err(|e| format!("failed to load libmpv: {e}"))?;
    let handle = lib
        .create_handle()
        .map_err(|e| format!("failed to create mpv handle: {e}"))?;

    for (opt, val) in [
        ("config", "no"),
        ("terminal", "no"),
        ("msg-level", "all=no"),
        ("audio", "no"),
        ("sub", "no"),
        ("ytdl", "no"),
        ("osc", "no"),
        ("osd-level", "0"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("hwdec", "no"),
        ("vo", "image"),
        ("vo-image-format", if is_png { "png" } else { "jpg" }),
        (
            "vo-image-jpeg-quality",
            if max_width == 0 || max_width >= 1080 {
                "95"
            } else {
                "84"
            },
        ),
        ("frames", "1"),
        ("start", "0"),
    ] {
        handle
            .set_option_string(opt, val)
            .map_err(|e| format!("mpv option {opt}={val} failed: {e}"))?;
    }
    let outdir_str = tmp_dir.0.to_string_lossy().into_owned();
    handle
        .set_option_string("vo-image-outdir", &outdir_str)
        .map_err(|e| format!("mpv option vo-image-outdir failed: {e}"))?;
    // Best-effort downscale inside FFmpeg swscale so library covers write a compact JPEG,
    // while `--max-width 0` preserves native full resolution for static desktop/lockscreen stills.
    if max_width > 0 {
        let vf = format!("scale={max_width}:-2");
        let _ = handle.set_option_string("vf", &vf);
    }

    handle
        .initialize()
        .map_err(|e| format!("mpv_initialize failed: {e}"))?;
    let input_str = input.to_string_lossy().into_owned();
    handle
        .command(&["loadfile", &input_str, "replace"])
        .map_err(|e| format!("mpv loadfile failed: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut finished = false;
    while Instant::now() < deadline {
        for ev in handle.drain_events_detailed() {
            match ev {
                frame_video::MpvEventKind::EndFile { .. } | frame_video::MpvEventKind::Shutdown => {
                    finished = true;
                }
                _ => {}
            }
        }
        if finished {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    drop(handle);

    let generated = std::fs::read_dir(&tmp_dir.0)
        .map_err(|e| format!("failed to read temp dir: {e}"))?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                e.eq_ignore_ascii_case("jpg")
                    || e.eq_ignore_ascii_case("jpeg")
                    || e.eq_ignore_ascii_case("png")
            })
        })
        .ok_or_else(|| "libmpv produced no cover image frame".to_string())?;

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let bytes = std::fs::read(&generated)
        .map_err(|e| format!("failed to read generated cover frame: {e}"))?;
    if !bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Err("generated cover frame is not a valid JPEG".to_string());
    }
    std::fs::write(&output, &bytes)
        .map_err(|e| format!("failed to write output thumbnail {}: {e}", output.display()))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn print_help() {
    eprintln!(
        "Usage: frame-tools <command> [options] (experimental Linux support)
        Headless commands:
          render-scene <in> --out <png> [--size WxH] [--time SEC] [--we-assets <path>]
          render-live2d <model3-or-dir> --out <png> [--width N] [--height N] [--time SEC]
          pkg-extract <pkg> <out-dir>
          tex-to-png <in> <out-dir>
          scene-dump <in>
          shader-audit [we-assets]
          compare <ref> <cand> [--diff-out <png>]
          list-library [--extra-dir <path>] [--type <kind>] [--we-assets <path>]
          show-config [--config <path>]
          video-thumb <video> <out.jpg>
          probe-libmpv [--mpv-dll <path>]
        Desktop commands (Wayland, see docs/linux.md):
          run-wallpaper [id-or-title-or-path] [--monitor NAME] [--fps N] [--volume 0..100] [--mute|--unmute] [--high-perf] [--we-assets <path>] [--config <path>] [--save] [--seconds N] [--interactive|--no-interactive]
          run-color [--fps N] [--seconds N] [--monitor NAME] [--no-pause]
          run-scene <scene-dir-or-pkg> [--fps N] [--seconds N] [--monitor NAME] [--we-assets <path>] [--no-pause] [--high-perf] [--mute] [--volume 0..100]
          run-live2d <model3-or-dir> [--fps N] [--seconds N] [--monitor NAME] [--high-perf] [--no-pause] [--no-tray]
          run-music [--source all|spotify|apple_music] [--fps N] [--seconds N] [--monitor NAME] [--no-visualizer] [--viz-style bars|mirror|wave] [--backdrop blur|gradient|minimal] [--exclude-browsers] [--fetch-hd-covers] [--music-background-wallpaper SCENE_DIR]
          run-video <video-gif-image-or-project-dir> [--seconds N] [--monitor NAME] [--scale fill|fit|stretch|center] [--backend software] [--unmute] [--volume 0..100] [--no-pause]
          run-stream <stream-project-dir> [--monitor NAME] [--unmute] [--seconds N] (needs yt-dlp)
          run-web <web-dir-or-html> [--fps N] [--seconds N] [--monitor NAME] [--no-pause] [--interactive|--no-interactive]
          test-web-shim [--seconds N]
          probe-desktop
          bench-video <video> [--seconds N] [--monitor NAME]
        Diagnostics:
          probe-audio [--seconds N]
        Unsupported commands:
          test-gdi-embed, bench-wgpu-24h2, run-app"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn memory_is_given_back_once_a_changed_display_has_settled() {
        let start = Instant::now();
        let mut changed_at = None;
        assert!(!trim_is_due(false, start, &mut changed_at));
        assert!(!trim_is_due(true, start, &mut changed_at));
        assert!(!trim_is_due(
            false,
            start + DISPLAY_SETTLES / 2,
            &mut changed_at
        ));
        // Another change starts the wait again.
        assert!(!trim_is_due(true, start + DISPLAY_SETTLES, &mut changed_at));
        assert!(trim_is_due(
            false,
            start + DISPLAY_SETTLES * 2,
            &mut changed_at
        ));
        assert!(!trim_is_due(
            false,
            start + DISPLAY_SETTLES * 4,
            &mut changed_at
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_video_diagnostics_describe_egl_and_decoder_preference() {
        for backend in [
            MpvRenderBackend::GpuNextD3d11ZeroCopy,
            MpvRenderBackend::GpuNextD3d11Copy,
            MpvRenderBackend::GpuD3d11,
        ] {
            assert_eq!(
                linux_video_backend_label(backend),
                "libmpv/EGL (hardware decoding)"
            );
        }
        assert_eq!(
            linux_video_backend_label(MpvRenderBackend::SoftwareFallback),
            "libmpv/EGL (hwdec=no)"
        );
    }

    #[test]
    fn cli_flag_parsing_works() {
        let args = vec![
            "--seconds".to_string(),
            "5".to_string(),
            "--presentation".to_string(),
            "hwnd".to_string(),
            "--synthetic".to_string(),
        ];
        assert_eq!(parse_u64_flag(&args, "--seconds", 2), 5);
        assert_eq!(parse_opt_u64_flag(&args, "--seconds"), Some(5));
        assert_eq!(parse_opt_u64_flag(&args, "--fps"), None);
        assert_eq!(parse_str_flag(&args, "--presentation"), Some("hwnd"));
        assert!(has_flag(&args, "--synthetic"));
        assert!(!has_flag(&args, "--missing"));
    }
}
