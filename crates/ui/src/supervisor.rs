//! Live background wallpaper worker supervisor backed by a Win32 RAII Job Object.
//!
//! Supports both single all-displays playback (`"default"`) and **independent per-monitor**
//! workers (`\\.\DISPLAY1`, `\\.\DISPLAY2`, ...) so multi-monitor users can run different
//! Scene, Video, Web, or Application wallpapers on each display simultaneously with 100%
//! crash isolation and zero leaked processes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use frame_desktop_host::HostWindow;
use frame_scene::{AppSettings, StreamTelemetry};
use serde::Serialize;

use crate::i18n::{tr_fmt, tr_or};
use crate::static_wallpaper::StaticWallpaperSyncer;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::PCWSTR;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const RETIRING_WORKER_MAX_WAIT: Duration = Duration::from_secs(12);

/// Serializable playback status pushed to the desktop UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisorStatus {
    /// `"running"`, `"paused"`, `"stopped"`, or `"error"`.
    pub state: String,
    /// Primary active wallpaper path (or first running monitor's wallpaper).
    pub active_path: Option<String>,
    /// Human-readable title of the active wallpaper(s).
    pub active_title: Option<String>,
    /// Number of active independent wallpaper workers.
    pub worker_count: usize,
    /// Primary active worker PID when running.
    pub pid: Option<u32>,
    /// Total live Working Set RAM across all running wallpaper workers in MiB.
    pub memory_mb: Option<f32>,
    /// `true` when any active worker is running the built-in Now Playing / Music wallpaper.
    pub music_active: bool,
    /// Live network & playback telemetry from the active stream worker (if streaming).
    pub stream_telemetry: Option<StreamTelemetry>,
    /// Total stream bytes downloaded across the entire `frame-rust` app session.
    pub session_network_bytes: u64,
    /// Whether playback is manually paused.
    pub paused: bool,
    /// Whether global audio is muted.
    pub muted: bool,
    /// Most recent launch or exit diagnostic, if any.
    pub last_error: Option<String>,
}

type SharedTelemetry = Arc<Mutex<Option<StreamTelemetry>>>;

struct WorkerSlot {
    monitor_key: String,
    wallpaper_path: PathBuf,
    title: String,
    child: Option<Child>,
    telemetry: SharedTelemetry,
}

/// RAII Win32 manual-reset named event used to detect when a newly spawned wallpaper worker
/// has painted its first frame so the previous worker can be retired with zero blank gap.
struct OwnedNamedEvent(HANDLE);

impl OwnedNamedEvent {
    fn create(name: &str) -> Option<Self> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string valid for the `CreateEventW` call.
        let handle =
            unsafe { CreateEventW(None, true, false, PCWSTR::from_raw(wide.as_ptr())) }.ok()?;
        Some(Self(handle))
    }

    fn is_signaled(&self) -> bool {
        // SAFETY: `self.0` is a live kernel event handle owned until `Drop`.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for OwnedNamedEvent {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Releases the event handle owned by this RAII guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct RetiringWorker {
    child: Child,
    monitor_key: String,
    ready_event: Option<OwnedNamedEvent>,
    started_at: Instant,
}

/// RAII Win32 Job Object ensuring all spawned child processes terminate on drop.
pub(crate) struct OwnedJobObject(HANDLE);

impl OwnedJobObject {
    pub(crate) fn new_kill_on_close() -> Result<Self, String> {
        // SAFETY: `CreateJobObjectW(None, None)` creates an anonymous Job Object handle.
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|e| format!("CreateJobObjectW failed: {e}"))?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` matches `JobObjectExtendedLimitInformation` and `handle` is valid.
        let res = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if let Err(e) = res {
            // SAFETY: Roll back handle on setup error.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(format!("SetInformationJobObject failed: {e}"));
        }
        Ok(Self(handle))
    }

    pub(crate) fn assign(&self, child: &Child) {
        let proc_handle = HANDLE(child.as_raw_handle());
        // SAFETY: Both handles are valid live Win32 kernel handles.
        unsafe {
            let _ = AssignProcessToJobObject(self.0, proc_handle);
        }
    }
}

impl Drop for OwnedJobObject {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Closing the Job Object triggers `KILL_ON_JOB_CLOSE` for all live workers.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Manages one or more isolated background wallpaper worker processes (all-displays or per-monitor).
pub struct WallpaperSupervisor {
    worker_exe: PathBuf,
    host_window: Option<HostWindow>,
    /// Ready events of workers drawing in `host_window`.
    host_ready: Vec<OwnedNamedEvent>,
    job: Option<OwnedJobObject>,
    workers: BTreeMap<String, WorkerSlot>,
    retiring: Vec<RetiringWorker>,
    completed_network_bytes: u64,
    next_event_seq: u64,
    paused: bool,
    last_error: Option<String>,
    static_syncer: StaticWallpaperSyncer,
}

impl WallpaperSupervisor {
    /// Creates a new supervisor resolving the sibling `frame-tools.exe` worker binary.
    #[must_use]
    pub fn new() -> Self {
        let worker_exe = resolve_worker_executable();
        let job = OwnedJobObject::new_kill_on_close().ok();
        Self {
            worker_exe,
            host_window: None,
            host_ready: Vec::new(),
            job,
            workers: BTreeMap::new(),
            retiring: Vec::new(),
            completed_network_bytes: 0,
            next_event_seq: 1,
            paused: false,
            last_error: None,
            static_syncer: StaticWallpaperSyncer::new(),
        }
    }

    /// Creates a supervisor whose workers draw inside `host` instead of on the desktop.
    #[must_use]
    pub fn for_host_window(host: HostWindow) -> Self {
        let mut supervisor = Self::new();
        supervisor.host_window = Some(host);
        supervisor
    }

    /// Returns `true` once every worker started in a host window reported that it is drawing.
    #[must_use]
    pub fn host_wallpapers_ready(&self) -> bool {
        self.host_ready.iter().all(OwnedNamedEvent::is_signaled)
    }

    /// Returns the resolved path of the background worker executable.
    #[must_use]
    pub fn worker_executable(&self) -> &Path {
        &self.worker_exe
    }

    /// Launches (or replaces) the wallpaper on `monitor_key` (`"default"` for all monitors, or a
    /// specific Windows display device name like `\\.\DISPLAY1`).
    pub fn apply_on_monitor(
        &mut self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        title: Option<String>,
        settings: &AppSettings,
    ) -> Result<(), String> {
        let key = if monitor_key.trim().is_empty() {
            "default".to_string()
        } else {
            monitor_key.trim().to_string()
        };

        let resolved_title = title.unwrap_or_else(|| {
            wallpaper_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_else(|| tr_or(&settings.language, "common.wallpaper", "Wallpaper"))
                .to_string()
        });

        self.paused = false;
        self.last_error = None;

        // Collect previously active children so they stay visible on the desktop while the
        // new worker initializes, then retire cleanly the instant frame 1 signals readiness.
        let mut old_children: Vec<Child> = Vec::new();
        let mut flushed_bytes: u64 = 0;
        if key == "default" {
            for (_, mut slot) in std::mem::take(&mut self.workers) {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&slot.telemetry));
                if let Some(c) = slot.child.take() {
                    old_children.push(c);
                }
            }
        } else {
            if let Some(mut old_default) = self.workers.remove("default") {
                flushed_bytes =
                    flushed_bytes.saturating_add(take_slot_bytes(&old_default.telemetry));
                if let Some(c) = old_default.child.take() {
                    old_children.push(c);
                }
            }
            if let Some(mut old_slot) = self.workers.remove(&key) {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&old_slot.telemetry));
                if let Some(c) = old_slot.child.take() {
                    old_children.push(c);
                }
            }
        }
        self.completed_network_bytes = self.completed_network_bytes.saturating_add(flushed_bytes);

        // Only attach a ready-event when there is a previous worker to retire or a loading screen.
        let (event_name, ready_event) = if old_children.is_empty() && self.host_window.is_none() {
            (None, None)
        } else {
            let seq = self.next_event_seq;
            self.next_event_seq = self.next_event_seq.wrapping_add(1);
            let name = format!("Local\\frame-rust-ready-{}-{seq}", std::process::id());
            let ev = OwnedNamedEvent::create(&name);
            (ev.as_ref().map(|_| name), ev)
        };

        let (child, telemetry) =
            match self.spawn_worker_process(&key, &wallpaper_path, settings, event_name.as_deref())
            {
                Ok(pair) => pair,
                Err(err) => {
                    // New spawn failed immediately: tear down displaced workers cleanly.
                    for mut c in old_children {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    return Err(err);
                }
            };

        // Keep at most the latest displaced worker(s) overlapping on this display; kill any older
        // stale retiring ones, but leave other displays' hand-offs running.
        self.terminate_retiring_children(&key);
        if !old_children.is_empty() {
            let mut ready_opt = ready_event;
            let now = Instant::now();
            for c in old_children {
                self.retiring.push(RetiringWorker {
                    child: c,
                    monitor_key: key.clone(),
                    ready_event: ready_opt.take(),
                    started_at: now,
                });
            }
        } else if let Some(ready) = ready_event {
            self.host_ready.push(ready);
        }

        let sync_key = key.clone();
        let sync_path = wallpaper_path.clone();
        self.workers.insert(
            key.clone(),
            WorkerSlot {
                monitor_key: key,
                wallpaper_path,
                title: resolved_title,
                child: Some(child),
                telemetry,
            },
        );
        // The screen saver must not replace the user's desktop or lock screen picture.
        if self.host_window.is_none()
            && (settings.sync_windows_wallpaper || settings.sync_windows_lockscreen)
        {
            let update_lockscreen = sync_key == "default"
                || self.workers.len() == 1
                || is_primary_monitor_key(&sync_key);
            self.static_syncer.schedule_apply(
                &sync_key,
                sync_path,
                self.worker_exe.clone(),
                settings,
                update_lockscreen,
            );
        }
        Ok(())
    }

    /// Synchronizes all currently active wallpapers to the static Windows desktop wallpaper
    /// and/or lock screen (used when the user enables sync while wallpapers are already running).
    pub fn sync_active_static_wallpapers(
        &self,
        settings: &AppSettings,
        sync_desktop: bool,
        sync_lockscreen: bool,
    ) {
        if !sync_desktop && !sync_lockscreen {
            return;
        }
        let mut effective = settings.clone();
        effective.sync_windows_wallpaper = sync_desktop;
        effective.sync_windows_lockscreen = sync_lockscreen;

        let mut lockscreen_scheduled = false;
        let primary_key = primary_monitor_key();
        for (mon_key, slot) in &self.workers {
            let wants_lock = sync_lockscreen
                && !lockscreen_scheduled
                && (mon_key == "default"
                    || self.workers.len() == 1
                    || primary_key
                        .as_deref()
                        .is_some_and(|pk| pk.eq_ignore_ascii_case(mon_key)));
            if wants_lock {
                lockscreen_scheduled = true;
            }
            self.static_syncer.schedule_apply(
                mon_key,
                slot.wallpaper_path.clone(),
                self.worker_exe.clone(),
                &effective,
                wants_lock,
            );
        }
        // Fallback if none of the active per-monitor keys matched the primary display.
        if sync_lockscreen
            && !lockscreen_scheduled
            && let Some((mon_key, slot)) = self.workers.iter().next()
        {
            effective.sync_windows_wallpaper = false;
            self.static_syncer.schedule_apply(
                mon_key,
                slot.wallpaper_path.clone(),
                self.worker_exe.clone(),
                &effective,
                true,
            );
        }
    }

    /// Restores the backed-up original Windows static desktop wallpaper asynchronously.
    pub fn restore_static_desktop(&self) {
        self.static_syncer.schedule_restore_desktop();
    }

    /// Restores the backed-up original Windows lock screen image asynchronously.
    pub fn restore_static_lockscreen(&self) {
        self.static_syncer.schedule_restore_lockscreen();
    }

    /// Launches a wallpaper across all displays (`"default"`).
    pub fn apply(
        &mut self,
        wallpaper_path: PathBuf,
        title: Option<String>,
        settings: &AppSettings,
    ) -> Result<(), String> {
        self.apply_on_monitor("default", wallpaper_path, title, settings)
    }

    /// Stops all active wallpaper workers and clears assignments.
    pub fn stop(&mut self) {
        self.terminate_all_children();
        self.workers.clear();
        self.paused = false;
        self.last_error = None;
    }

    /// Pauses or resumes all active wallpapers (stopping workers while paused for guaranteed 0% GPU).
    pub fn set_paused(&mut self, paused: bool, settings: &AppSettings) -> Result<(), String> {
        if self.paused == paused {
            return Ok(());
        }
        self.paused = paused;
        if paused {
            self.terminate_all_children();
            Ok(())
        } else {
            self.last_error = None;
            let keys: Vec<String> = self.workers.keys().cloned().collect();
            for key in keys {
                let path = self.workers[&key].wallpaper_path.clone();
                let (child, telemetry) = self.spawn_worker_process(&key, &path, settings, None)?;
                if let Some(slot) = self.workers.get_mut(&key) {
                    slot.child = Some(child);
                    slot.telemetry = telemetry;
                }
            }
            Ok(())
        }
    }

    /// Stops a single per-monitor worker if active (used when rescoping the default display).
    pub fn stop_monitor(&mut self, monitor_key: &str) {
        self.terminate_retiring_children(monitor_key);
        if let Some(mut slot) = self.workers.remove(monitor_key) {
            self.completed_network_bytes = self
                .completed_network_bytes
                .saturating_add(take_slot_bytes(&slot.telemetry));
            if let Some(mut child) = slot.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// Restarts all active wallpaper workers using zero-gap overlap hotswap so updated
    /// properties or settings take effect with zero desktop flash.
    pub fn reload(&mut self, settings: &AppSettings) -> Result<(), String> {
        self.reload_matching(|_| true, settings)
    }

    /// Restarts only active workers whose wallpaper path matches `predicate`.
    pub fn reload_matching<F>(&mut self, predicate: F, settings: &AppSettings) -> Result<(), String>
    where
        F: Fn(&Path) -> bool,
    {
        if self.workers.is_empty() || self.paused {
            return Ok(());
        }
        let targets: Vec<(String, PathBuf, String)> = self
            .workers
            .iter()
            .filter(|(_, s)| predicate(&s.wallpaper_path))
            .map(|(k, s)| (k.clone(), s.wallpaper_path.clone(), s.title.clone()))
            .collect();
        if targets.is_empty() {
            return Ok(());
        }
        self.last_error = None;
        for (key, path, title) in targets {
            self.apply_on_monitor(&key, path, Some(title), settings)?;
        }
        Ok(())
    }

    /// Restarts only the workers showing `normalized_key`, leaving other monitors untouched.
    pub fn reload_wallpaper(
        &mut self,
        normalized_key: &str,
        settings: &AppSettings,
    ) -> Result<(), String> {
        if self.paused {
            return Ok(());
        }
        let targets: Vec<(String, PathBuf, String)> = self
            .workers
            .iter()
            .filter(|(_, s)| {
                frame_scene::normalize_wallpaper_key(&s.wallpaper_path) == normalized_key
            })
            .map(|(k, s)| (k.clone(), s.wallpaper_path.clone(), s.title.clone()))
            .collect();
        for (key, path, title) in targets {
            self.apply_on_monitor(&key, path, Some(title), settings)?;
        }
        Ok(())
    }

    /// Returns the primary active wallpaper path, if any.
    #[must_use]
    pub fn active_path(&self) -> Option<&Path> {
        self.workers
            .get("default")
            .or_else(|| self.workers.values().next())
            .map(|s| s.wallpaper_path.as_path())
    }

    /// Returns `true` if `path` is currently assigned to any running or paused worker.
    #[must_use]
    pub fn has_active_path(&self, normalized_key: &str) -> bool {
        self.workers
            .values()
            .any(|s| frame_scene::normalize_wallpaper_key(&s.wallpaper_path) == normalized_key)
    }

    /// Returns whether manual pause is enabled.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Returns `true` while an active worker has reported live streaming telemetry.
    #[must_use]
    pub fn has_stream_telemetry(&self) -> bool {
        self.workers
            .values()
            .any(|s| s.child.is_some() && s.telemetry.lock().ok().is_some_and(|g| g.is_some()))
    }

    /// Returns `true` while an overlap-hotswap transition still has a previous worker waiting to retire.
    #[must_use]
    pub fn has_retiring(&self) -> bool {
        !self.retiring.is_empty()
    }

    /// Polls liveness of all active worker children and retires overlap-hotswap workers once the
    /// replacement signals readiness; returns `true` if any active worker exited.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        for slot in self.workers.values_mut() {
            let Some(child) = slot.child.as_mut() else {
                continue;
            };
            match child.try_wait() {
                Ok(Some(exit)) => {
                    slot.child = None;
                    self.completed_network_bytes = self
                        .completed_network_bytes
                        .saturating_add(take_slot_bytes(&slot.telemetry));
                    if !exit.success() {
                        let detail = read_last_worker_error_line();
                        let msg = detail.unwrap_or_else(|| {
                            format!("Worker ({}) exited with status {exit}", slot.monitor_key)
                        });
                        tracing::error!(
                            monitor = %slot.monitor_key,
                            wallpaper = %slot.wallpaper_path.display(),
                            "wallpaper worker failed: {msg}"
                        );
                        self.last_error = Some(msg);
                    }
                    changed = true;
                }
                Ok(None) => {}
                Err(e) => {
                    slot.child = None;
                    self.last_error = Some(format!("Failed to poll worker process: {e}"));
                    changed = true;
                }
            }
        }
        self.poll_retiring();
        changed
    }

    fn poll_retiring(&mut self) {
        if self.retiring.is_empty() {
            return;
        }
        // Only one worker displaced by a replacement holds its ready event, so match by display key.
        let ready_keys: BTreeSet<String> = self
            .retiring
            .iter()
            .filter(|r| {
                r.ready_event
                    .as_ref()
                    .is_some_and(OwnedNamedEvent::is_signaled)
            })
            .map(|r| r.monitor_key.clone())
            .collect();
        let mut idx = 0;
        while idx < self.retiring.len() {
            let r = &mut self.retiring[idx];
            let replacement_gone = self
                .workers
                .get(&r.monitor_key)
                .is_none_or(|s| s.child.is_none());
            let timed_out = r.started_at.elapsed() >= RETIRING_WORKER_MAX_WAIT;
            let already_exited = matches!(r.child.try_wait(), Ok(Some(_)) | Err(_));
            let ready = ready_keys.contains(&r.monitor_key);
            if already_exited || ready || replacement_gone || timed_out {
                let mut retired = self.retiring.swap_remove(idx);
                if !already_exited {
                    let _ = retired.child.kill();
                    let _ = retired.child.wait();
                }
            } else {
                idx += 1;
            }
        }
    }

    /// Queries total live Working Set memory across all running workers in MiB.
    #[must_use]
    pub fn worker_memory_mb(&self) -> Option<f32> {
        let mut total_bytes: usize = 0;
        let mut any = false;
        for slot in self.workers.values() {
            let Some(child) = slot.child.as_ref() else {
                continue;
            };
            let handle = HANDLE(child.as_raw_handle());
            let mut pmc = PROCESS_MEMORY_COUNTERS {
                cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                ..Default::default()
            };
            // SAFETY: `handle` is a live child process handle and `pmc.cb` matches the struct size.
            if unsafe {
                GetProcessMemoryInfo(
                    handle,
                    &mut pmc,
                    size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                )
            }
            .is_ok()
            {
                total_bytes = total_bytes.saturating_add(pmc.WorkingSetSize);
                any = true;
            }
        }
        any.then(|| (total_bytes as f32) / (1024.0 * 1024.0))
    }

    /// Builds a serializable snapshot of the supervisor state for the UI.
    #[must_use]
    pub fn status(&self, settings: &AppSettings) -> SupervisorStatus {
        let running_count = self.workers.values().filter(|s| s.child.is_some()).count();
        let state = if self.paused && !self.workers.is_empty() {
            "paused"
        } else if running_count > 0 {
            "running"
        } else if self.last_error.is_some() {
            "error"
        } else {
            "stopped"
        };

        let first = self
            .workers
            .get("default")
            .or_else(|| self.workers.values().next());
        let active_title = if self.workers.len() > 1 {
            let count = self.workers.len().to_string();
            Some(tr_fmt(
                &settings.language,
                "status.displaysActive",
                "{count} displays active",
                &[("count", count.as_str())],
            ))
        } else {
            first.map(|s| s.title.clone())
        };

        let (stream_telemetry, active_bytes) = self.aggregate_stream_telemetry();
        let music_active = self
            .workers
            .values()
            .any(|s| s.child.is_some() && frame_scene::is_music_wallpaper_dir(&s.wallpaper_path));

        SupervisorStatus {
            state: state.to_string(),
            active_path: first.map(|s| s.wallpaper_path.to_string_lossy().into_owned()),
            active_title,
            worker_count: running_count,
            pid: first.and_then(|s| s.child.as_ref().map(Child::id)),
            memory_mb: self.worker_memory_mb(),
            music_active,
            stream_telemetry,
            session_network_bytes: self.completed_network_bytes.saturating_add(active_bytes),
            paused: self.paused,
            muted: settings.muted,
            last_error: self.last_error.clone(),
        }
    }

    fn aggregate_stream_telemetry(&self) -> (Option<StreamTelemetry>, u64) {
        let mut active_bytes: u64 = 0;
        let mut primary: Option<StreamTelemetry> = None;
        for (key, slot) in &self.workers {
            let Ok(guard) = slot.telemetry.lock() else {
                continue;
            };
            let Some(ref tel) = *guard else {
                continue;
            };
            active_bytes = active_bytes.saturating_add(tel.session_bytes);
            if key == "default" || primary.is_none() {
                primary = Some(tel.clone());
            } else if let Some(ref mut acc) = primary {
                acc.speed_bps = acc.speed_bps.saturating_add(tel.speed_bps);
                acc.peak_speed_bps = acc.peak_speed_bps.max(tel.peak_speed_bps);
                acc.session_bytes = acc.session_bytes.saturating_add(tel.session_bytes);
            }
        }
        (primary, active_bytes)
    }

    fn spawn_worker_process(
        &mut self,
        monitor_key: &str,
        wallpaper_path: &Path,
        settings: &AppSettings,
        ready_event_name: Option<&str>,
    ) -> Result<(Child, SharedTelemetry), String> {
        if !self.worker_exe.is_file() {
            let msg = format!(
                "Wallpaper worker `{}` not found. Build workspace with `cargo build --release -p frame-tools -p frame-ui`.",
                self.worker_exe.display()
            );
            self.last_error = Some(msg.clone());
            return Err(msg);
        }

        let (effective_volume, effective_muted) = settings.effective_audio_for_path(wallpaper_path);
        let mut cmd = Command::new(&self.worker_exe);
        cmd.arg("run-wallpaper")
            .arg(wallpaper_path)
            .arg("--no-tray")
            .arg("--fps")
            .arg(settings.target_fps.to_string())
            .arg("--volume")
            .arg(effective_volume.to_string());
        if monitor_key != "default" {
            cmd.arg("--monitor").arg(monitor_key);
        } else if settings.display_mode.eq_ignore_ascii_case("span") {
            cmd.arg("--span");
        }
        if let Some(host) = self.host_window {
            // The host window covers the screen itself, so pause rules must not apply.
            cmd.arg("--host-window")
                .arg(host.hwnd.to_string())
                .arg("--no-pause");
            if host.fit {
                cmd.arg("--fit-host");
            }
        }
        if let Some(ev_name) = ready_event_name {
            cmd.arg("--ready-event").arg(ev_name);
        }
        if effective_muted {
            cmd.arg("--mute");
        } else {
            cmd.arg("--unmute");
        }
        if settings.high_perf_gpu {
            cmd.arg("--high-perf");
        }
        if let Some(we_assets) = &settings.we_assets_override {
            cmd.arg("--we-assets").arg(we_assets);
        }
        if frame_scene::is_music_wallpaper_dir(wallpaper_path) {
            cmd.arg("--source")
                .arg(&settings.music.source_filter)
                .arg(if settings.music.visualizer_enabled {
                    "--visualizer"
                } else {
                    "--no-visualizer"
                })
                .arg("--viz-style")
                .arg(&settings.music.visualizer_style)
                .arg("--backdrop")
                .arg(&settings.music.backdrop_style);
            if !settings.music.show_album_art {
                cmd.arg("--no-art");
            }
            if !settings.music.show_track_info {
                cmd.arg("--no-info");
            }
            if !settings.music.show_progress {
                cmd.arg("--no-progress");
            }
            if settings.music.exclude_browsers {
                cmd.arg("--exclude-browsers");
            }
            if !settings.music.show_controls {
                cmd.arg("--no-controls");
            }
        }
        let stderr_stdio = open_worker_stderr_log()
            .map(Stdio::from)
            .unwrap_or_else(Stdio::null);
        // Spawn at normal CPU priority so initial `.tex` decoding and DX12 shader setup finish
        // as fast as possible; the worker drops itself to `BELOW_NORMAL_PRIORITY_CLASS` once
        // frame 1 has presented. Stream workers emit `frame-net:{json}` telemetry on stdout.
        let is_stream = frame_scene::is_stream_wallpaper_dir(wallpaper_path)
            || wallpaper_path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(frame_scene::STREAM_MANIFEST_FILE));
        cmd.stdin(Stdio::null())
            .stdout(if is_stream {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(stderr_stdio)
            .creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| {
            let msg = format!("Failed to launch wallpaper worker: {e}");
            self.last_error = Some(msg.clone());
            msg
        })?;
        let telemetry: SharedTelemetry = Arc::new(Mutex::new(None));
        if is_stream && let Some(stdout) = child.stdout.take() {
            let sink = Arc::clone(&telemetry);
            thread::spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    if let Some(tel) = StreamTelemetry::parse_line(&line)
                        && let Ok(mut guard) = sink.lock()
                    {
                        *guard = Some(tel);
                    }
                }
            });
        }
        if let Some(job) = &self.job {
            job.assign(&child);
        }
        Ok((child, telemetry))
    }

    /// Kills retiring workers that overlap `monitor_key` (`"default"` overlaps every display).
    fn terminate_retiring_children(&mut self, monitor_key: &str) {
        for mut r in self.retiring.extract_if(.., |r| {
            monitor_key == "default" || r.monitor_key == "default" || r.monitor_key == monitor_key
        }) {
            let _ = r.child.kill();
            let _ = r.child.wait();
        }
    }

    fn terminate_all_children(&mut self) {
        self.terminate_retiring_children("default");
        let mut flushed: u64 = 0;
        for slot in self.workers.values_mut() {
            flushed = flushed.saturating_add(take_slot_bytes(&slot.telemetry));
            terminate_slot(slot);
        }
        self.completed_network_bytes = self.completed_network_bytes.saturating_add(flushed);
    }
}

fn take_slot_bytes(telemetry: &SharedTelemetry) -> u64 {
    telemetry
        .lock()
        .ok()
        .and_then(|mut g| g.take().map(|t| t.session_bytes))
        .unwrap_or(0)
}

fn primary_monitor_key() -> Option<String> {
    frame_desktop_host::enumerate_monitors()
        .ok()?
        .into_iter()
        .find(|m| m.is_primary)
        .map(|m| m.device_name)
}

fn is_primary_monitor_key(monitor_key: &str) -> bool {
    primary_monitor_key().is_some_and(|pk| pk.eq_ignore_ascii_case(monitor_key))
}

fn worker_stderr_log_path() -> PathBuf {
    crate::logs_dir().join("worker-last.log")
}

fn open_worker_stderr_log() -> Option<std::fs::File> {
    let dir = crate::logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(worker_stderr_log_path())
        .ok()
}

fn read_last_worker_error_line() -> Option<String> {
    let text = std::fs::read_to_string(worker_stderr_log_path()).ok()?;
    text.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|line| {
            let trimmed = line.strip_prefix("Error:").unwrap_or(line).trim();
            if trimmed.len() > 160 {
                format!("{}…", &trimmed[..157])
            } else {
                trimmed.to_string()
            }
        })
}

fn terminate_slot(slot: &mut WorkerSlot) {
    if let Some(mut child) = slot.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Default for WallpaperSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WallpaperSupervisor {
    fn drop(&mut self) {
        self.terminate_all_children();
    }
}

/// Resolves `frame-tools.exe` beside the current executable (with workspace target fallbacks).
#[must_use]
pub fn resolve_worker_executable() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let nested = dir.join("bin").join("frame-tools.exe");
        if nested.is_file() {
            return nested;
        }
        let sibling = dir.join("frame-tools.exe");
        if sibling.is_file() {
            return sibling;
        }
        // Handle `target/<profile>/deps/` and `target/<profile>/build/<crate>/<hash>/out/` test binaries.
        for ancestor in dir.ancestors().skip(1).take(5) {
            let candidate = ancestor.join("frame-tools.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    #[cfg(debug_assertions)]
    {
        let debug = PathBuf::from("target/debug/frame-tools.exe");
        if debug.is_file() {
            return debug;
        }
    }
    let release = PathBuf::from("target/release/frame-tools.exe");
    if release.is_file() {
        return release;
    }
    PathBuf::from("target/debug/frame-tools.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_initializes_job_object_and_reports_stopped_status() {
        let sup = WallpaperSupervisor::new();
        let settings = AppSettings::default();
        let st = sup.status(&settings);
        assert_eq!(st.state, "stopped");
        assert_eq!(st.worker_count, 0);
        assert!(st.pid.is_none());
        assert!(!st.paused);
    }

    fn idle_child() -> Child {
        Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .expect("spawn idle child")
    }

    /// Supervisor with a replacement running and an old worker retiring on each of `keys`.
    fn supervisor_mid_handoff(keys: &[&str]) -> WallpaperSupervisor {
        let mut sup = WallpaperSupervisor::new();
        for key in keys {
            sup.workers.insert(
                key.to_string(),
                WorkerSlot {
                    monitor_key: key.to_string(),
                    wallpaper_path: PathBuf::new(),
                    title: String::new(),
                    child: Some(idle_child()),
                    telemetry: Arc::new(Mutex::new(None)),
                },
            );
            let name = format!(
                "Local\\frame-rust-test-{}-{key}-{:p}",
                std::process::id(),
                &sup
            );
            sup.retiring.push(RetiringWorker {
                child: idle_child(),
                monitor_key: key.to_string(),
                ready_event: OwnedNamedEvent::create(&name),
                started_at: Instant::now(),
            });
        }
        sup
    }

    fn retiring_keys(sup: &WallpaperSupervisor) -> Vec<&str> {
        sup.retiring
            .iter()
            .map(|r| r.monitor_key.as_str())
            .collect()
    }

    #[test]
    fn ready_signal_retires_only_its_own_display() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D1", "D2"]);
        let event = sup.retiring[0].ready_event.as_ref().expect("event").0;
        // SAFETY: `event` is a live event handle owned by `sup.retiring[0]`.
        unsafe { windows::Win32::System::Threading::SetEvent(event) }.expect("signal");
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D2"]);
    }

    #[test]
    fn stale_retiring_cleanup_is_scoped_to_the_display() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        sup.terminate_retiring_children("D2");
        assert_eq!(retiring_keys(&sup), ["D1"]);
        sup.terminate_retiring_children("default");
        assert!(sup.retiring.is_empty());
    }
}
