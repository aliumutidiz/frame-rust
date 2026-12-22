//! Direct-stream YouTube wallpaper runner backed by external `yt-dlp` and dynamically loaded
//! LGPL-2.1 `libmpv-2.dll`.
//!
//! Design & security invariants:
//! - Requires `libmpv-2.dll` (never falls back to WebView2 for streams).
//! - Resolves stream URLs ONCE per worker process (shared across all monitors).
//! - Never logs, persists, or passes signed `googlevideo.com` URLs on command lines.
//! - Uses `CREATE_NO_WINDOW`, hardened `yt-dlp` flags, `--`, and `KillOnCloseJob` dropped
//!   BEFORE joining pipe readers so cancellation/timeout never deadlocks.
//! - Handles `MPV_EVENT_END_FILE`, `keep-open=yes` + `eof-reached`, ~6h signed-URL expiry
//!   (proactive 5h refresh), livestream resume refresh, and bounded exponential backoff.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use frame_audio::OtherAudioMonitor;
use frame_desktop_host::{
    DesktopHost, DesktopHostConfig, FullscreenPauseScope, KillOnCloseJob, PausePolicy,
    SurfaceCompositionHint, enable_per_monitor_dpi_awareness,
};
use frame_scene::{
    AppSettings, STREAM_MANIFEST_FILE, STREAM_TELEMETRY_PREFIX, StreamManifest, StreamTelemetry,
    find_external_ytdlp, validate_stream_media_url, youtube_stream_format_selector_with_protocol,
};
use frame_video::{
    MPV_END_FILE_REASON_ERROR, MpvEventKind, MpvLibrary, MpvRenderBackend, StreamLoadOptions,
    VideoPlayer, VideoPlayerConfig, VideoScaleMode,
};
use serde_json::Value;

use crate::{build_pause_policy, has_flag, install_ctrlc_flag, parse_opt_u64_flag, parse_str_flag};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 64 * 1024;
/// Proactively re-resolve signed YouTube URLs before their ~6-hour TTL expires.
const PROACTIVE_REFRESH_INTERVAL: Duration = Duration::from_secs(5 * 60 * 60);
/// Re-resolve livestreams when resuming from an auto-pause longer than this window.
const LIVE_UNPAUSE_REFRESH_AFTER: Duration = Duration::from_secs(60);
/// Re-resolve VODs when resuming from an auto-pause longer than this window.
const VOD_UNPAUSE_REFRESH_AFTER: Duration = Duration::from_secs(4 * 60 * 60);
const TELEMETRY_INTERVAL: Duration = Duration::from_secs(1);
/// Backoff delays for transient network/expiry errors (caps retry loop cleanly).
const RETRY_BACKOFF_SECS: &[u64] = &[2, 5, 15, 30, 60];
const MAX_CONSECUTIVE_FAILURES: usize = 6;

/// Resolved media stream URLs held strictly in memory (never written to disk or logged).
#[derive(Debug, Clone)]
pub(crate) struct ResolvedStream {
    pub video_url: String,
    pub audio_url: Option<String>,
    pub user_agent: Option<String>,
    pub protocol: String,
    pub is_live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ResolveErrorKind {
    Transient,
    Terminal,
}

#[derive(Debug, Clone)]
struct ResolveError {
    kind: ResolveErrorKind,
    message: String,
}

/// Tiny CLI probe (`frame-tools probe-libmpv`) so `frame-ui` checks `libmpv-2.dll` availability
/// without duplicating DLL search paths.
pub(crate) fn cmd_probe_libmpv(args: &[String]) -> Result<(), String> {
    let mpv_dll = parse_str_flag(args, "--mpv-dll").map(Path::new);
    let lib = MpvLibrary::load(mpv_dll).map_err(|e| e.to_string())?;
    let (maj, min) = lib.api_version();
    println!("{}|{maj}.{min}", lib.loaded_path().display());
    Ok(())
}

/// Main worker entry point for `stream.json` direct-stream YouTube wallpapers.
pub(crate) fn cmd_run_stream(args: &[String]) -> Result<(), String> {
    let input = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .ok_or_else(|| "missing <stream-project-dir> argument".to_string())?;
    let flag_args = &args[1..];

    let input_path = Path::new(input);
    let stream_dir = if input_path.is_file()
        && input_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(STREAM_MANIFEST_FILE))
    {
        input_path.parent().unwrap_or(input_path)
    } else {
        input_path
    };

    let manifest = StreamManifest::load_from_dir(stream_dir)?;

    let scale_str = parse_str_flag(flag_args, "--scale").unwrap_or("fill");
    let scale_mode = VideoScaleMode::parse(scale_str)
        .ok_or_else(|| format!("invalid --scale `{scale_str}` (use fill|fit|stretch|center)"))?;
    let backend_str = parse_str_flag(flag_args, "--backend").unwrap_or("gpu-next-zero-copy");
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
    let muted_flag = !has_flag(flag_args, "--unmute");
    let effective_include_audio = manifest.include_audio;
    let base_muted = muted_flag || !effective_include_audio;

    let mpv_dll = parse_str_flag(flag_args, "--mpv-dll").map(Path::new);
    let d3d11_adapter = parse_str_flag(flag_args, "--adapter").map(str::to_string);
    let max_seconds = parse_opt_u64_flag(flag_args, "--seconds");
    let synthetic = has_flag(flag_args, "--synthetic");
    let ready_event = parse_str_flag(flag_args, "--ready-event").map(str::to_string);
    let span_all = has_flag(flag_args, "--span");
    let target_monitor = parse_str_flag(flag_args, "--monitor").map(str::to_string);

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

    // Direct streaming strictly requires libmpv (WebView2 cannot play split DASH / YouTube HLS).
    let mpv_lib = MpvLibrary::load(mpv_dll).map_err(|_| {
        "Direct YouTube streaming requires libmpv-2.dll (not found). Install a release build with libmpv-2.dll, or use Download & Save instead.".to_string()
    })?;

    // Check yt-dlp up front with a clear message.
    let ytdlp_path = find_external_ytdlp().ok_or_else(|| {
        "yt-dlp is not installed. Install it externally (for example: `winget install yt-dlp.yt-dlp`), or set FRAME_YTDLP_PATH.".to_string()
    })?;

    let stop = install_ctrlc_flag()?;

    // Resolve stream URLs ONCE before starting overlap hotswap / creating windows so the
    // previous wallpaper stays visible during yt-dlp resolution. Prefer HLS (`m3u8_native`)
    // to avoid YouTube's TVHTML5 HTTP 403 failures, falling back to HTTPS if needed.
    let mut prefer_hls = true;
    let mut resolved = match resolve_stream_url(&ytdlp_path, &manifest, &stop, prefer_hls) {
        Ok(s) => s,
        Err(err) if err.kind == ResolveErrorKind::Transient && !stop.load(Ordering::Acquire) => {
            eprintln!(
                "HLS resolve failed ({}); retrying with HTTPS fallback.",
                err.message
            );
            prefer_hls = false;
            resolve_stream_url(&ytdlp_path, &manifest, &stop, prefer_hls).map_err(|e| e.message)?
        }
        Err(err) => return Err(err.message),
    };
    let mut resolved_at = Instant::now();

    let saved_settings =
        AppSettings::load_or_default(&AppSettings::default_path()).unwrap_or_default();
    let pause_policy = if has_flag(flag_args, "--no-pause") || synthetic {
        PausePolicy::disabled()
    } else {
        build_pause_policy(&saved_settings, fullscreen_scope)
    };
    let watch_other_audio = !base_muted && !synthetic && saved_settings.mute_on_other_audio;

    let _ = enable_per_monitor_dpi_awareness();
    let mut host = DesktopHost::new(DesktopHostConfig {
        composition_hint,
        pause_policy,
        enable_raw_mouse_input: false,
        synthetic_host: synthetic,
        target_monitor,
        start_hidden: ready_event.is_some(),
        span_all_monitors: span_all,
        host_window: crate::parse_host_window(flag_args),
    })
    .map_err(|e| e.to_string())?;

    let display_ov = saved_settings.display_override_for_path(Path::new(input));
    let player_cfg = VideoPlayerConfig {
        backend,
        scale_mode,
        muted: base_muted,
        volume,
        speed: if resolved.is_live { 1.0 } else { speed },
        brightness: ((display_ov.brightness - 1.0) * 100.0) as f64,
        contrast: ((display_ov.contrast - 1.0) * 100.0) as f64,
        saturation: ((display_ov.saturation - 1.0) * 100.0) as f64,
        hue: (display_ov.hue / 1.8) as f64,
        gamma: ((display_ov.gamma - 1.0) * 100.0) as f64,
        loop_file: !resolved.is_live,
        d3d11_adapter,
        stream_mode: true,
        stream_include_audio: effective_include_audio,
    };

    let load_opts = StreamLoadOptions {
        is_live: resolved.is_live,
        include_audio: effective_include_audio,
    };

    let primary_dev = host
        .windows()
        .iter()
        .find(|w| w.monitor().is_primary)
        .or_else(|| host.windows().first())
        .map(|w| w.monitor().device_name.clone());

    let mut players: HashMap<String, VideoPlayer> = HashMap::new();
    let mut pending_audio: HashMap<String, bool> = HashMap::new();
    for win in host.windows() {
        let dev = win.monitor().device_name.clone();
        let is_audio_owner = primary_dev.as_deref() == Some(dev.as_str());
        let mut cfg = player_cfg.clone();
        if !is_audio_owner {
            cfg.muted = true;
        }
        let player = VideoPlayer::attach_to_hwnd(&mpv_lib, win.hwnd_isize(), cfg)
            .map_err(|e| e.to_string())?;
        if let Some(ref ua) = resolved.user_agent {
            let _ = player.set_user_agent(ua);
        }
        player
            .load_stream(&resolved.video_url, &load_opts)
            .map_err(|e| e.to_string())?;
        if resolved.audio_url.is_some() && effective_include_audio {
            pending_audio.insert(dev.clone(), true);
        }
        players.insert(dev, player);
    }

    println!(
        "frame-rust YouTube direct stream active (id=yt-{}, proto={}, live={}, quality={}, audio={}, monitors={}).",
        manifest.video_id,
        resolved.protocol,
        resolved.is_live,
        manifest.quality,
        effective_include_audio,
        players.len()
    );

    let mut revealed = ready_event.is_none();
    let mut other_audio_mon = watch_other_audio.then(crate::start_other_audio_monitor);
    let start = Instant::now();
    let pause_poll_interval = Duration::from_millis(500);
    let mut last_pause_check = Instant::now();
    let mut last_telemetry_emit = Instant::now();
    let mut last_bytes_sample = Instant::now();
    let mut session_bytes_acc: f64 = 0.0;
    let mut peak_speed_bps: u64 = 0;
    let mut paused_since: Option<Instant> = None;
    let mut needs_refresh = false;
    let mut next_retry_at: Option<Instant> = None;
    let mut consecutive_failures: usize = 0;
    let mut last_refresh_trigger: Option<Instant> = None;
    let mut loaded_once_on_protocol = false;
    let mut tried_alternate_protocol = false;
    let mut logged_hwdec = false;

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
        if events.quit_requested {
            break;
        }

        if !events.topology_diff.is_empty() {
            for removed in &events.topology_diff.removed {
                players.remove(removed);
                pending_audio.remove(removed);
            }
            for added in &events.topology_diff.added {
                if let Some(win) = host
                    .windows()
                    .iter()
                    .find(|w| w.monitor().device_name == added.device_name)
                {
                    let mut cfg = player_cfg.clone();
                    cfg.muted = true; // Additional hot-plugged monitor stays muted to avoid echo.
                    let player = VideoPlayer::attach_to_hwnd(&mpv_lib, win.hwnd_isize(), cfg)
                        .map_err(|e| e.to_string())?;
                    if let Some(ref ua) = resolved.user_agent {
                        let _ = player.set_user_agent(ua);
                    }
                    player
                        .load_stream(&resolved.video_url, &load_opts)
                        .map_err(|e| e.to_string())?;
                    if resolved.audio_url.is_some() && effective_include_audio {
                        pending_audio.insert(added.device_name.clone(), true);
                    }
                    players.insert(added.device_name.clone(), player);
                }
            }
        }

        let other_audio_active = other_audio_mon
            .as_ref()
            .is_some_and(OtherAudioMonitor::is_other_app_playing);
        let eff_muted = base_muted || events.app_rule_mute || other_audio_active;
        let all_paused = events.all_monitors_paused();

        if all_paused {
            if paused_since.is_none() {
                paused_since = Some(Instant::now());
                frame_desktop_host::trim_process_working_set();
            }
        } else if let Some(since) = paused_since.take() {
            let max_stale = if resolved.is_live {
                LIVE_UNPAUSE_REFRESH_AFTER
            } else {
                VOD_UNPAUSE_REFRESH_AFTER
            };
            if since.elapsed() >= max_stale {
                needs_refresh = true;
            }
        }

        // Poll mpv lifecycle events on every monitor.
        for (name, player) in &mut players {
            let is_audio_owner = primary_dev.as_deref() == Some(name.as_str());
            let should_pause = events.pause_states.get(name).is_some_and(|r| r.is_paused());
            let _ = player.set_paused(should_pause);
            let _ = player.set_muted(if is_audio_owner { eff_muted } else { true });

            for ev in player.drain_events_detailed() {
                match ev {
                    MpvEventKind::Shutdown => {
                        stop.store(true, Ordering::Release);
                    }
                    MpvEventKind::FileLoaded => {
                        consecutive_failures = 0;
                        next_retry_at = None;
                        loaded_once_on_protocol = true;
                        tried_alternate_protocol = false;
                        if pending_audio.remove(name).unwrap_or(false)
                            && let Some(ref audio_url) = resolved.audio_url
                            && let Err(err) = player.add_audio_track(audio_url)
                        {
                            eprintln!(
                                "Failed to attach audio stream on {name} (yt-{}): {err}",
                                manifest.video_id
                            );
                        }
                        if !revealed {
                            revealed = true;
                            host.reveal_windows();
                            if let Some(ref ev_name) = ready_event {
                                frame_desktop_host::signal_named_event(ev_name);
                            }
                            frame_desktop_host::lower_process_priority_below_normal();
                        }
                    }
                    MpvEventKind::EndFile { reason, error }
                        if reason == MPV_END_FILE_REASON_ERROR =>
                    {
                        if !loaded_once_on_protocol && !tried_alternate_protocol {
                            prefer_hls = !prefer_hls;
                            tried_alternate_protocol = true;
                            let next_proto = if prefer_hls { "HLS" } else { "HTTPS" };
                            eprintln!(
                                "Stream failed on {name} (yt-{}, proto={}, code={error}); switching to {next_proto} fallback.",
                                manifest.video_id, resolved.protocol
                            );
                            last_refresh_trigger = Some(Instant::now());
                            next_retry_at = None;
                            needs_refresh = true;
                        } else {
                            eprintln!(
                                "Stream ended with error on {name} (yt-{}, proto={}, code={error}); scheduling refresh.",
                                manifest.video_id, resolved.protocol
                            );
                            // Debounce simultaneous errors across multiple monitors.
                            if last_refresh_trigger
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
                            {
                                last_refresh_trigger = Some(Instant::now());
                                needs_refresh = true;
                            }
                        }
                    }
                    _ => {}
                }
            }

            if resolved.is_live
                && !all_paused
                && player.eof_reached()
                && last_refresh_trigger.is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
            {
                last_refresh_trigger = Some(Instant::now());
                needs_refresh = true;
            }
        }

        // Reveal fallback in case initial buffering takes >8s so overlap hotswap still finishes cleanly.
        if !revealed && start.elapsed() >= Duration::from_secs(8) {
            revealed = true;
            host.reveal_windows();
            if let Some(ref ev_name) = ready_event {
                frame_desktop_host::signal_named_event(ev_name);
            }
            frame_desktop_host::lower_process_priority_below_normal();
        }

        if !logged_hwdec && revealed && start.elapsed() >= Duration::from_secs(3) {
            for (name, player) in &players {
                let st = player.query_stats();
                if st.video_width.is_some() || start.elapsed() >= Duration::from_secs(8) {
                    logged_hwdec = true;
                    eprintln!(
                        "Stream playing [{name}] yt-{}: {}x{} @ {:.0}fps codec={} proto={} hwdec={} vo={}",
                        manifest.video_id,
                        st.video_width.unwrap_or(0),
                        st.video_height.unwrap_or(0),
                        st.estimated_fps.unwrap_or(0.0),
                        st.video_codec.as_deref().unwrap_or("unknown"),
                        resolved.protocol,
                        st.active_hwdec.as_deref().unwrap_or("none"),
                        st.active_vo.as_deref().unwrap_or("unknown"),
                    );
                    if st.active_hwdec.as_deref() == Some("no") {
                        eprintln!(
                            "Note [{name}]: software decode active for yt-{} (try 1080p or check GPU drivers).",
                            manifest.video_id
                        );
                    }
                }
            }
        }

        // Emit structured network/playback telemetry on stdout for `frame-ui`.
        if last_telemetry_emit.elapsed() >= TELEMETRY_INTERVAL {
            let dt = last_bytes_sample.elapsed().as_secs_f64().clamp(0.0, 10.0);
            last_bytes_sample = Instant::now();
            last_telemetry_emit = Instant::now();

            let mut total_speed_bps: u64 = 0;
            let mut primary_stats = None;
            let mut total_dropped: u64 = 0;
            for (name, player) in &players {
                let st = player.query_stats();
                total_speed_bps =
                    total_speed_bps.saturating_add(st.cache_speed_bps.unwrap_or(0).max(0) as u64);
                total_dropped =
                    total_dropped.saturating_add(st.dropped_frames.unwrap_or(0).max(0) as u64);
                if primary_dev.as_deref() == Some(name.as_str()) || primary_stats.is_none() {
                    primary_stats = Some(st);
                }
            }

            if !all_paused {
                session_bytes_acc += (total_speed_bps as f64) * dt;
            }
            if total_speed_bps > peak_speed_bps {
                peak_speed_bps = total_speed_bps;
            }

            if let Some(st) = primary_stats {
                let telemetry = StreamTelemetry {
                    video_id: manifest.video_id.clone(),
                    protocol: resolved.protocol.clone(),
                    speed_bps: total_speed_bps,
                    peak_speed_bps,
                    session_bytes: session_bytes_acc.max(0.0) as u64,
                    buffer_secs: st.cache_duration_secs.unwrap_or(0.0).max(0.0),
                    video_bitrate_bps: st.video_bitrate_bps.unwrap_or(0.0).max(0.0) as u64,
                    audio_bitrate_bps: st.audio_bitrate_bps.unwrap_or(0.0).max(0.0) as u64,
                    width: st.video_width.and_then(|v| u32::try_from(v).ok()),
                    height: st.video_height.and_then(|v| u32::try_from(v).ok()),
                    fps: st.estimated_fps.filter(|f| f.is_finite() && *f > 0.0),
                    codec: st.video_codec.as_deref().map(format_short_codec),
                    hwdec: st.active_hwdec.filter(|s| !s.is_empty()),
                    dropped_frames: total_dropped,
                    is_live: resolved.is_live,
                    paused: all_paused,
                    elapsed_secs: start.elapsed().as_secs(),
                };
                if let Ok(json) = serde_json::to_string(&telemetry) {
                    let mut out = std::io::stdout().lock();
                    let _ = writeln!(out, "{STREAM_TELEMETRY_PREFIX}{json}");
                    let _ = out.flush();
                }
            }
        }

        // Proactive refresh before YouTube's ~6h signed URL expiry.
        if !all_paused && resolved_at.elapsed() >= PROACTIVE_REFRESH_INTERVAL {
            needs_refresh = true;
        }

        // Run debounced shared re-resolution strictly when not paused and retry window allows.
        let retry_ready = next_retry_at.is_none_or(|at| Instant::now() >= at);
        if needs_refresh && !all_paused && retry_ready {
            needs_refresh = false;
            match resolve_stream_url(&ytdlp_path, &manifest, &stop, prefer_hls) {
                Ok(fresh) => {
                    resolved = fresh;
                    resolved_at = Instant::now();
                    consecutive_failures = 0;
                    next_retry_at = None;
                    loaded_once_on_protocol = false;
                    logged_hwdec = false;
                    let opts = StreamLoadOptions {
                        is_live: resolved.is_live,
                        include_audio: effective_include_audio,
                    };
                    for (name, player) in &players {
                        if let Some(ref ua) = resolved.user_agent {
                            let _ = player.set_user_agent(ua);
                        }
                        let _ = player.load_stream(&resolved.video_url, &opts);
                        if resolved.audio_url.is_some() && effective_include_audio {
                            pending_audio.insert(name.clone(), true);
                        }
                    }
                }
                Err(err) => {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    if err.kind == ResolveErrorKind::Terminal {
                        if let Some(ref mut mon) = other_audio_mon {
                            mon.stop();
                        }
                        return Err(err.message);
                    }
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    if consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                        if let Some(ref mut mon) = other_audio_mon {
                            mon.stop();
                        }
                        return Err(format!(
                            "Stream disconnected after {MAX_CONSECUTIVE_FAILURES} retries: {}",
                            err.message
                        ));
                    }
                    let delay = next_retry_delay_secs(consecutive_failures).unwrap_or(60);
                    eprintln!(
                        "Stream refresh failed (attempt {consecutive_failures}/{MAX_CONSECUTIVE_FAILURES}): {}; retrying in {delay}s",
                        err.message
                    );
                    next_retry_at = Some(Instant::now() + Duration::from_secs(delay));
                    needs_refresh = true;
                }
            }
        }

        host.wait_for_events(500);
    }

    if let Some(ref mut mon) = other_audio_mon {
        mon.stop();
    }
    drop(players);
    drop(host);
    Ok(())
}

fn next_retry_delay_secs(attempt_1_based: usize) -> Option<u64> {
    if attempt_1_based == 0 {
        return RETRY_BACKOFF_SECS.first().copied();
    }
    let idx = (attempt_1_based - 1).min(RETRY_BACKOFF_SECS.len() - 1);
    RETRY_BACKOFF_SECS.get(idx).copied()
}

fn resolve_stream_url(
    ytdlp_path: &Path,
    manifest: &StreamManifest,
    stop: &Arc<AtomicBool>,
    prefer_hls: bool,
) -> Result<ResolvedStream, ResolveError> {
    let quality = manifest.parsed_quality();
    let selector = youtube_stream_format_selector_with_protocol(
        quality,
        manifest.include_audio,
        manifest.is_live,
        prefer_hls,
    );
    let format_sort = format!("res:{},fps", quality.max_height());

    let mut cmd = Command::new(ytdlp_path);
    cmd.creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("PYTHONPATH")
        .env_remove("PYTHONHOME")
        .env_remove("PYTHONSTARTUP")
        .current_dir(std::env::temp_dir())
        .args([
            "--ignore-config",
            "--no-plugin-dirs",
            "--no-exec",
            "--no-playlist",
            "--use-extractors",
            "youtube",
            "--no-cookies",
            "--no-cache-dir",
            "--no-warnings",
            "--socket-timeout",
            "15",
            "--retries",
            "2",
            "--dump-single-json",
            "--skip-download",
            "-S",
        ])
        .arg(&format_sort)
        .arg("-f")
        .arg(&selector)
        .arg("--")
        .arg(&manifest.source_url);

    let mut child = cmd.spawn().map_err(|e| ResolveError {
        kind: ResolveErrorKind::Terminal,
        message: format!("Failed to start yt-dlp: {e}"),
    })?;
    let job = KillOnCloseJob::create().ok();
    if let Some(ref j) = job {
        let _ = j.assign_child(&child);
    }

    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let out_h = thread::spawn(move || read_capped(out_pipe, MAX_JSON_BYTES));
    let err_h = thread::spawn(move || read_capped(err_pipe, MAX_STDERR_BYTES));

    let started = Instant::now();
    let exit_code = loop {
        if stop.load(Ordering::Acquire) {
            let _ = child.kill();
            drop(job);
            let _ = child.wait();
            let _ = out_h.join();
            let _ = err_h.join();
            return Err(ResolveError {
                kind: ResolveErrorKind::Terminal,
                message: "Stopped.".to_string(),
            });
        }
        if started.elapsed() >= RESOLVE_TIMEOUT {
            let _ = child.kill();
            drop(job);
            let _ = child.wait();
            let _ = out_h.join();
            let _ = err_h.join();
            return Err(ResolveError {
                kind: ResolveErrorKind::Transient,
                message: "yt-dlp stream resolve timed out.".to_string(),
            });
        }
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            Ok(None) => thread::sleep(Duration::from_millis(40)),
            Err(e) => {
                let _ = child.kill();
                drop(job);
                let _ = child.wait();
                return Err(ResolveError {
                    kind: ResolveErrorKind::Transient,
                    message: format!("Failed waiting for yt-dlp: {e}"),
                });
            }
        }
    };
    drop(job);
    let stdout = out_h.join().unwrap_or_default();
    let stderr = err_h.join().unwrap_or_default();

    if exit_code != 0 {
        let err_str = String::from_utf8_lossy(&stderr);
        return Err(classify_ytdlp_error(&err_str));
    }

    let root: Value = serde_json::from_slice(&stdout).map_err(|e| ResolveError {
        kind: ResolveErrorKind::Transient,
        message: format!("Invalid yt-dlp stream metadata: {e}"),
    })?;
    parse_resolved_stream_json(&root, manifest.include_audio, manifest.is_live).map_err(|msg| {
        ResolveError {
            kind: ResolveErrorKind::Transient,
            message: msg,
        }
    })
}

fn parse_resolved_stream_json(
    root: &Value,
    include_audio: bool,
    fallback_is_live: bool,
) -> Result<ResolvedStream, String> {
    let is_live = root
        .get("is_live")
        .and_then(Value::as_bool)
        .unwrap_or(fallback_is_live);

    let (video_url, audio_url) =
        if let Some(reqs) = root.get("requested_formats").and_then(Value::as_array) {
            let v = reqs
                .first()
                .and_then(|f| f.get("url"))
                .and_then(Value::as_str)
                .ok_or_else(|| "yt-dlp returned no video stream URL.".to_string())?;
            let a = if include_audio {
                reqs.get(1)
                    .and_then(|f| f.get("url"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            } else {
                None
            };
            (v.to_string(), a)
        } else {
            let v = root
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| "yt-dlp returned no playable stream URL.".to_string())?;
            (v.to_string(), None)
        };

    validate_stream_media_url(&video_url)?;
    if let Some(ref a_url) = audio_url {
        validate_stream_media_url(a_url)?;
    }

    let user_agent = root
        .get("requested_formats")
        .and_then(Value::as_array)
        .and_then(|reqs| reqs.first())
        .and_then(|f| f.get("http_headers"))
        .or_else(|| root.get("http_headers"))
        .and_then(|h| h.get("User-Agent"))
        .and_then(Value::as_str)
        .map(|s| {
            s.chars()
                .filter(|c| !c.is_control())
                .take(256)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty());

    let raw_proto = root
        .get("requested_formats")
        .and_then(Value::as_array)
        .and_then(|reqs| reqs.first())
        .and_then(|f| f.get("protocol"))
        .or_else(|| root.get("protocol"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let protocol = if raw_proto.to_ascii_lowercase().contains("m3u8")
        || video_url.contains("hls_variant")
        || video_url.contains(".m3u8")
    {
        "HLS".to_string()
    } else {
        "HTTPS".to_string()
    };

    Ok(ResolvedStream {
        video_url,
        audio_url,
        user_agent,
        protocol,
        is_live,
    })
}

fn format_short_codec(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if low.contains("vp9") || low.contains("vp09") {
        "VP9".to_string()
    } else if low.contains("av1") || low.contains("av01") {
        "AV1".to_string()
    } else if low.contains("h264") || low.contains("avc") {
        "H.264".to_string()
    } else if low.contains("hevc") || low.contains("h265") {
        "HEVC".to_string()
    } else {
        raw.trim().chars().take(16).collect()
    }
}

fn classify_ytdlp_error(stderr: &str) -> ResolveError {
    let line = stderr
        .lines()
        .map(str::trim)
        .rfind(|l| l.starts_with("ERROR:"))
        .or_else(|| stderr.lines().map(str::trim).rfind(|l| !l.is_empty()))
        .unwrap_or("");
    let low = line.to_ascii_lowercase();
    let terminal = low.contains("private video")
        || low.contains("video unavailable")
        || low.contains("removed")
        || (low.contains("age") && low.contains("confirm"))
        || low.contains("sign in to confirm")
        || low.contains("live event will begin")
        || low.contains("this live stream recording is not available");

    let msg = if low.contains("private video") {
        "This video is private and cannot be streamed.".to_string()
    } else if low.contains("video unavailable") || low.contains("removed") {
        "This YouTube video is unavailable or has been removed.".to_string()
    } else if low.contains("sign in to confirm") || low.contains("bot") {
        "YouTube requested bot verification. Try again later or update external yt-dlp.".to_string()
    } else if low.contains("age") && low.contains("confirm") {
        "Age-restricted videos require sign-in and are not supported.".to_string()
    } else if line.is_empty() {
        "yt-dlp failed to resolve the YouTube stream.".to_string()
    } else {
        let clean = line.trim_start_matches("ERROR:").trim();
        let clipped: String = clean
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(200)
            .collect();
        clipped
    };

    ResolveError {
        kind: if terminal {
            ResolveErrorKind::Terminal
        } else {
            ResolveErrorKind::Transient
        },
        message: msg,
    }
}

fn read_capped<R: Read>(pipe: Option<R>, cap: usize) -> Vec<u8> {
    let Some(mut reader) = pipe else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(4096.min(cap));
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let rem = cap.saturating_sub(out.len());
                if rem > 0 {
                    out.extend_from_slice(&buf[..n.min(rem)]);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_and_split_stream_json() {
        let single = serde_json::json!({
            "is_live": true,
            "url": "https://manifest.googlevideo.com/api/manifest/hls_variant/live.m3u8"
        });
        let s = parse_resolved_stream_json(&single, true, false).expect("single ok");
        assert!(s.is_live);
        assert!(s.audio_url.is_none());

        let split = serde_json::json!({
            "is_live": false,
            "requested_formats": [
                { "url": "https://rr1---sn-abc.googlevideo.com/videoplayback?mime=video" },
                { "url": "https://rr1---sn-abc.googlevideo.com/videoplayback?mime=audio" }
            ]
        });
        let silent = parse_resolved_stream_json(&split, false, false).expect("split silent ok");
        assert!(silent.audio_url.is_none());

        let with_audio = parse_resolved_stream_json(&split, true, false).expect("split audio ok");
        assert!(with_audio.audio_url.is_some());

        let evil = serde_json::json!({
            "is_live": false,
            "url": "https://evil.example.com/stream.mp4"
        });
        assert!(parse_resolved_stream_json(&evil, false, false).is_err());
    }

    #[test]
    fn classifies_terminal_vs_transient_errors() {
        assert_eq!(
            classify_ytdlp_error("ERROR: Private video").kind,
            ResolveErrorKind::Terminal
        );
        assert_eq!(
            classify_ytdlp_error("ERROR: Sign in to confirm you're not a bot").kind,
            ResolveErrorKind::Terminal
        );
        assert_eq!(
            classify_ytdlp_error("ERROR: HTTP Error 403: Forbidden").kind,
            ResolveErrorKind::Transient
        );
        assert_eq!(
            classify_ytdlp_error("ERROR: Unable to download webpage: timed out").kind,
            ResolveErrorKind::Transient
        );
    }

    #[test]
    fn backoff_schedule_caps_at_60s() {
        assert_eq!(next_retry_delay_secs(1), Some(2));
        assert_eq!(next_retry_delay_secs(2), Some(5));
        assert_eq!(next_retry_delay_secs(3), Some(15));
        assert_eq!(next_retry_delay_secs(4), Some(30));
        assert_eq!(next_retry_delay_secs(5), Some(60));
        assert_eq!(next_retry_delay_secs(9), Some(60));
    }
}
