//! Live background wallpaper worker supervisor backed by a Win32 RAII Job Object.
//!
//! Supports both single all-displays playback (`"default"`) and **independent per-monitor**
//! workers (`\\.\DISPLAY1`, `\\.\DISPLAY2`, ...) so multi-monitor users can run different
//! Scene, Video, Web, or Application wallpapers on each display simultaneously with 100%
//! crash isolation and zero leaked processes.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
#[cfg(windows)]
use std::mem::size_of;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use frame_scene::{AppSettings, LIVE_CHANGES_FLAG, StreamTelemetry, WallpaperSound, WorkerChange};
use serde::Serialize;

use crate::i18n::{tr_fmt, tr_or};
#[cfg(target_os = "linux")]
use crate::linux::worker::{
    OwnedJobObject, OwnedNamedEvent, die_with_parent, terminate_child, tree_memory_mb,
    wait_for_stopping_workers,
};
use crate::static_wallpaper::StaticWallpaperSyncer;
use crate::trial::{Slot, Snapshot, plan_restore};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
#[cfg(windows)]
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
#[cfg(windows)]
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
#[cfg(windows)]
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
#[cfg(windows)]
use windows::core::PCWSTR;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Generous upper bound before retiring an un-signaled previous worker (prevents premature
/// desktop blanks on heavy scenes while still guarding against hung workers, #86).
const RETIRING_WORKER_MAX_WAIT: Duration = Duration::from_secs(60);
/// How long a replaced wallpaper stays behind the new one where the desktop animates that into
/// view. Hyprland's own animation takes 0.4 s, and as long as KDE's fade leaves room for slower ones.
#[cfg(target_os = "linux")]
const ENTRANCE: Duration = Duration::from_millis(700);

/// Serializable playback status pushed to the desktop UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SupervisorStatus {
    /// `"running"`, `"paused"`, `"stopped"`, or `"error"`.
    pub state: String,
    /// Primary active wallpaper path (or first running monitor's wallpaper).
    pub active_path: Option<String>,
    /// Wallpapers that have a live worker now; an assigned one whose worker failed is not here.
    pub playing_paths: Vec<String>,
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

// Every worker has stdin, also one that started without loading any sound.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkerAudio {
    Loaded,
    Muted,
    /// Another worker already plays this wallpaper's sound.
    Duplicate,
}

struct WorkerSlot {
    monitor_key: String,
    wallpaper_path: PathBuf,
    title: String,
    child: Option<Child>,
    telemetry: SharedTelemetry,
    audio: WorkerAudio,
    /// Signaled by the worker when its first frame is on screen (#86).
    #[cfg(windows)]
    ready_event: Option<OwnedNamedEvent>,
    #[cfg(windows)]
    ready_signaled: bool,
    /// Whether the UI still has to say that this wallpaper was applied.
    #[cfg(windows)]
    announce_ready: bool,
}

/// RAII Win32 manual-reset named event used to detect when a newly spawned wallpaper worker
/// has painted its first frame so the previous worker can be retired with zero blank gap.
#[cfg(windows)]
struct OwnedNamedEvent(HANDLE);

#[cfg(windows)]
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

#[cfg(windows)]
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

/// What a displaced worker was showing, to restore it if its replacement fails.
#[cfg(target_os = "linux")]
struct Displaced {
    slot_key: String,
    wallpaper_path: PathBuf,
    title: String,
    telemetry: SharedTelemetry,
    audio: WorkerAudio,
}

struct RetiringWorker {
    child: Child,
    monitor_key: String,
    #[cfg(target_os = "linux")]
    ready_event: Option<OwnedNamedEvent>,
    /// For an all-displays worker split into per-monitor ones: the slots that take over its
    /// monitors, each with its own ready event. All of them have to paint before it stops.
    #[cfg(target_os = "linux")]
    heirs: Vec<(String, Option<OwnedNamedEvent>)>,
    /// When everything that replaces it had painted.
    #[cfg(target_os = "linux")]
    painted_at: Option<Instant>,
    /// The monitors that take over from a split all-displays worker.
    #[cfg(windows)]
    heirs: Vec<String>,
    wallpaper_path: PathBuf,
    /// Kept so that the worker can come back if its replacement fails (#86).
    #[cfg(windows)]
    title: String,
    #[cfg(windows)]
    telemetry: SharedTelemetry,
    started_at: Instant,
}

/// RAII Win32 Job Object ensuring all spawned child processes terminate on drop.
#[cfg(windows)]
pub(crate) struct OwnedJobObject(HANDLE);

#[cfg(windows)]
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

#[cfg(windows)]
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
    job: Option<OwnedJobObject>,
    workers: BTreeMap<String, WorkerSlot>,
    retiring: Vec<RetiringWorker>,
    completed_network_bytes: u64,
    next_event_seq: u64,
    paused: bool,
    last_error: Option<String>,
    /// Wallpapers that painted their first frame since the UI last asked.
    #[cfg(windows)]
    ready_titles: Vec<String>,
    /// While a wallpaper is only tried, the Windows desktop and lock screen pictures stay.
    hold_static_sync: bool,
    /// [`Self::stop`] was the last word, so a monitor change must not start anything.
    #[cfg(target_os = "linux")]
    halted: bool,
    /// Displaced workers by PID.
    #[cfg(target_os = "linux")]
    displaced: BTreeMap<u32, Displaced>,
    /// How long a new wallpaper takes to come into view after its first frame.
    #[cfg(target_os = "linux")]
    entrance: Duration,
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
            job,
            workers: BTreeMap::new(),
            retiring: Vec::new(),
            completed_network_bytes: 0,
            next_event_seq: 1,
            paused: false,
            last_error: None,
            #[cfg(windows)]
            ready_titles: Vec::new(),
            hold_static_sync: false,
            #[cfg(target_os = "linux")]
            halted: false,
            #[cfg(target_os = "linux")]
            displaced: BTreeMap::new(),
            #[cfg(target_os = "linux")]
            // The tests set it themselves, whatever desktop they run on.
            entrance: if !cfg!(test)
                && frame_desktop_host::DesktopHost::animates_new_wallpapers()
            {
                ENTRANCE
            } else {
                Duration::ZERO
            },
            static_syncer: StaticWallpaperSyncer::new(),
        }
    }

    /// The processes that show wallpapers now.
    #[cfg(windows)]
    pub fn worker_ids(&self) -> Vec<u32> {
        let children = self.workers.values().filter_map(|slot| slot.child.as_ref());
        children.map(Child::id).collect()
    }

    /// Lets `child` end when the app does.
    #[cfg(windows)]
    pub fn adopt(&self, child: &Child) {
        if let Some(job) = &self.job {
            job.assign(child);
        }
    }

    /// Returns the resolved path of the background worker executable.
    #[must_use]
    pub fn worker_executable(&self) -> &Path {
        &self.worker_exe
    }

    /// Deletes the cache of the wallpapers that are no longer on any display, or all of it when the
    /// setting is off. `applied` is about to replace what `monitor_key` shows.
    #[cfg(windows)]
    fn tidy_wallpaper_cache(&self, monitor_key: &str, applied: &Path, settings: &AppSettings) {
        // The tests must not touch the folder of the real application.
        if cfg!(test) {
            return;
        }
        let mut in_use = Vec::new();
        if settings.uses_wallpaper_cache() {
            in_use.push(applied);
        }
        // `default` replaces what every display shows.
        if settings.uses_wallpaper_cache() && !matches!(monitor_key, "" | "default") {
            let running = self
                .workers
                .iter()
                .map(|(k, slot)| (k, &slot.wallpaper_path));
            // At startup the displays get their wallpapers one by one: count the saved ones.
            let saved = settings
                .monitors
                .iter()
                .map(|(k, m)| (k, &m.wallpaper_path));
            let others = running.chain(saved).filter(|(k, _)| *k != monitor_key);
            in_use.extend(others.map(|(_, path)| path.as_path()));
            in_use.extend(
                settings
                    .other_monitors
                    .iter()
                    .map(|m| m.wallpaper_path.as_path()),
            );
        }
        frame_scene::wallpaper_cache::keep_only(in_use);
    }

    /// Launches (or replaces) the wallpaper on `monitor_key` (`"default"` for all monitors, or a
    /// specific Windows display device name like `\\.\DISPLAY1`). The other monitors keep
    /// showing what they showed.
    pub fn apply_on_monitor(
        &mut self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        title: Option<String>,
        settings: &AppSettings,
    ) -> Result<(), String> {
        #[cfg(windows)]
        self.tidy_wallpaper_cache(monitor_key.trim(), &wallpaper_path, settings);
        let connected = connected_monitors();
        self.apply_with_monitors(monitor_key, wallpaper_path, title, settings, &connected)
    }

    #[cfg(target_os = "linux")]
    fn apply_with_monitors(
        &mut self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        title: Option<String>,
        settings: &AppSettings,
        connected: &BTreeSet<String>,
    ) -> Result<(), String> {
        let key = if monitor_key.trim().is_empty() {
            "default".to_string()
        } else {
            monitor_key.trim().to_string()
        };
        #[cfg(target_os = "linux")]
        let key = {
            self.halted = false;
            if key == "default" {
                key
            } else if let Some(target) = crate::linux::monitors::plan_target(
                &key,
                settings.resolved_default_monitor(),
                settings.monitors.keys(),
                connected,
            ) {
                target
            } else {
                tracing::info!(monitor = %key, "monitor not connected; its wallpaper stays saved");
                return Ok(());
            }
        };

        // One display given what all displays already show needs no worker of its own.
        let key = match self.workers.get("default") {
            Some(all) if all.wallpaper_path == wallpaper_path => "default".to_string(),
            _ => key,
        };

        let resolved_title = title.unwrap_or_else(|| {
            wallpaper_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_else(|| tr_or(&settings.language, "common.wallpaper", "Wallpaper"))
                .to_string()
        });

        let was_paused = std::mem::replace(&mut self.paused, false);
        self.last_error = None;

        #[cfg(target_os = "linux")]
        self.remember_displaced(&key);

        // Collect previously active children so they stay visible on the desktop while the
        // new worker initializes, then retire cleanly the instant frame 1 signals readiness.
        let mut old_children: Vec<(Child, PathBuf)> = Vec::new();
        let mut split: Option<WorkerSlot> = None;
        let mut flushed_bytes: u64 = 0;
        if key == "default" {
            for (_, mut slot) in std::mem::take(&mut self.workers) {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&slot.telemetry));
                if let Some(c) = slot.child.take() {
                    old_children.push((c, slot.wallpaper_path));
                }
            }
        } else {
            split = self.workers.remove("default");
            if let Some(old_default) = &split {
                flushed_bytes =
                    flushed_bytes.saturating_add(take_slot_bytes(&old_default.telemetry));
            }
            if let Some(mut old_slot) = self.workers.remove(&key) {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&old_slot.telemetry));
                if let Some(c) = old_slot.child.take() {
                    old_children.push((c, old_slot.wallpaper_path));
                }
            }
        }
        self.completed_network_bytes = self.completed_network_bytes.saturating_add(flushed_bytes);

        // Applying ends the pause, so the other displays get their wallpapers back too.
        if was_paused && let Err(err) = self.start_paused_slots(settings) {
            tracing::warn!("could not resume the other displays: {err}");
        }

        // Only attach an overlap ready-event when there is at least one previous worker to retire.
        let (event_name, mut ready_event) = if old_children.is_empty() && split.is_none() {
            (None, None)
        } else {
            self.new_ready_event()
        };

        let sync_path = wallpaper_path.clone();
        let slot = match self.start_slot(
            &key,
            wallpaper_path,
            resolved_title,
            settings,
            event_name.as_deref(),
            None,
        ) {
            Ok(slot) => slot,
            Err(err) => {
                // New spawn failed immediately: tear down displaced workers cleanly, but leave
                // an all-displays worker covering the other monitors.
                for (c, _) in old_children {
                    terminate_child(c);
                }
                if let Some(all) = split {
                    self.workers.insert("default".to_string(), all);
                }
                return Err(err);
            }
        };

        // Keep at most the latest displaced worker(s) overlapping on this display; kill any older
        // stale retiring ones, but leave other displays' hand-offs running.
        self.terminate_retiring_children(&key);
        if !old_children.is_empty() {
            let now = Instant::now();
            for (c, wallpaper_path) in old_children {
                self.retiring.push(RetiringWorker {
                    child: c,
                    wallpaper_path,
                    monitor_key: key.clone(),
                    ready_event: if split.is_none() {
                        ready_event.take()
                    } else {
                        None
                    },
                    heirs: Vec::new(),
                    painted_at: None,
                    started_at: now,
                });
            }
        }

        self.workers.insert(key.clone(), slot);
        if let Some(mut all) = split {
            let mut heirs = vec![(key.clone(), ready_event)];
            for monitor in connected {
                if self.workers.contains_key(monitor) {
                    continue;
                }
                let (event_name, ready_event) = self.new_ready_event();
                let path = all.wallpaper_path.clone();
                match self.start_slot(
                    monitor,
                    path,
                    all.title.clone(),
                    settings,
                    event_name.as_deref(),
                    None,
                ) {
                    Ok(slot) => {
                        self.workers.insert(monitor.clone(), slot);
                        heirs.push((monitor.clone(), ready_event));
                    }
                    Err(err) => tracing::warn!("could not keep the wallpaper on {monitor}: {err}"),
                }
            }
            if let Some(child) = all.child.take() {
                self.retiring.push(RetiringWorker {
                    child,
                    wallpaper_path: all.wallpaper_path,
                    monitor_key: "default".to_string(),
                    ready_event: None,
                    heirs,
                    painted_at: None,
                    started_at: Instant::now(),
                });
            }
        }
        if !self.hold_static_sync
            && (settings.sync_windows_wallpaper || settings.sync_windows_lockscreen)
        {
            let update_lockscreen =
                key == "default" || self.workers.len() == 1 || is_primary_monitor_key(&key);
            self.static_syncer.schedule_apply(
                &key,
                sync_path,
                self.worker_exe.clone(),
                settings,
                update_lockscreen,
            );
        }
        self.restore_audio_with_monitors(settings, connected);
        Ok(())
    }

    /// Windows hands over like before the PR: a ready event per worker, the old worker stays
    /// until the new one has painted, and libmpv workers never overlap (#86, #91).
    #[cfg(windows)]
    fn apply_with_monitors(
        &mut self,
        monitor_key: &str,
        wallpaper_path: PathBuf,
        title: Option<String>,
        settings: &AppSettings,
        connected: &BTreeSet<String>,
    ) -> Result<(), String> {
        let key = if monitor_key.trim().is_empty() {
            "default".to_string()
        } else {
            monitor_key.trim().to_string()
        };

        // One display given what all displays already show needs no worker of its own.
        let key = match self.workers.get("default") {
            Some(all) if all.wallpaper_path == wallpaper_path => "default".to_string(),
            _ => key,
        };

        let resolved_title = title.unwrap_or_else(|| {
            wallpaper_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_else(|| tr_or(&settings.language, "common.wallpaper", "Wallpaper"))
                .to_string()
        });

        let was_paused = std::mem::replace(&mut self.paused, false);
        self.last_error = None;

        // Previous slots stay on screen while the new worker loads.
        let mut displaced: Vec<WorkerSlot> = Vec::new();
        let mut split: Option<WorkerSlot> = None;
        let mut flushed_bytes: u64 = 0;
        if key == "default" {
            for (_, slot) in std::mem::take(&mut self.workers) {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&slot.telemetry));
                if slot.child.is_some() {
                    displaced.push(slot);
                }
            }
        } else {
            split = self.workers.remove("default");
            if let Some(all) = &split {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&all.telemetry));
            }
            if let Some(old) = self.workers.remove(&key) {
                flushed_bytes = flushed_bytes.saturating_add(take_slot_bytes(&old.telemetry));
                if old.child.is_some() {
                    displaced.push(old);
                }
            }
        }
        self.completed_network_bytes = self.completed_network_bytes.saturating_add(flushed_bytes);

        // Applying ends the pause, so the other displays get their wallpapers back too.
        if was_paused && let Err(err) = self.start_paused_slots(settings) {
            tracing::warn!("could not resume the other displays: {err}");
        }

        // Their picture is taken while they are still there, for the new one to fade from (#181).
        let fade_from = settings
            .smooth_transition
            .then(|| keep_pictures(displaced.iter().chain(split.iter())))
            .flatten();

        // libmpv can freeze on NVIDIA when two video workers overlap on one monitor (#91), so
        // the old ones stop before the new one starts.
        let avoid_overlap = is_mpv_video_wallpaper(&wallpaper_path)
            || displaced
                .iter()
                .chain(split.iter())
                .any(|s| is_mpv_video_wallpaper(&s.wallpaper_path));
        if avoid_overlap {
            self.terminate_retiring_children(&key);
            for mut old in displaced.drain(..) {
                terminate_slot(&mut old);
            }
            if let Some(all) = split.as_mut() {
                terminate_slot(all);
            }
        }

        let (event_name, ready_event) = self.new_ready_event();
        let sync_path = wallpaper_path.clone();
        let mut slot = match self.start_slot(
            &key,
            wallpaper_path,
            resolved_title,
            settings,
            event_name.as_deref(),
            fade_from.as_deref(),
        ) {
            Ok(slot) => slot,
            Err(err) => {
                // Keep showing what was there instead of a blank screen (#86).
                for old in displaced {
                    self.workers.insert(old.monitor_key.clone(), old);
                }
                if let Some(all) = split {
                    self.workers.insert("default".to_string(), all);
                }
                return Err(err);
            }
        };
        slot.expect_first_frame(ready_event, true);

        // Keep at most the latest displaced worker(s) overlapping on this display; kill any older
        // stale retiring ones, but leave other displays' hand-offs running.
        self.terminate_retiring_children(&key);
        let now = Instant::now();
        for old in displaced {
            if let Some(child) = old.child {
                self.retiring.push(RetiringWorker {
                    child,
                    monitor_key: key.clone(),
                    heirs: Vec::new(),
                    wallpaper_path: old.wallpaper_path,
                    title: old.title,
                    telemetry: old.telemetry,
                    started_at: now,
                });
            }
        }

        self.workers.insert(key.clone(), slot);
        if let Some(mut all) = split {
            // The other monitors keep the all-displays wallpaper, each in a worker of its own.
            let mut heirs = vec![key.clone()];
            for monitor in connected {
                if self.workers.contains_key(monitor) {
                    continue;
                }
                let (event_name, ready_event) = self.new_ready_event();
                match self.start_slot(
                    monitor,
                    all.wallpaper_path.clone(),
                    all.title.clone(),
                    settings,
                    event_name.as_deref(),
                    None,
                ) {
                    Ok(mut slot) => {
                        slot.expect_first_frame(ready_event, false);
                        self.workers.insert(monitor.clone(), slot);
                        heirs.push(monitor.clone());
                    }
                    Err(err) => tracing::warn!("could not keep the wallpaper on {monitor}: {err}"),
                }
            }
            if let Some(child) = all.child.take() {
                self.retiring.push(RetiringWorker {
                    child,
                    monitor_key: "default".to_string(),
                    heirs,
                    wallpaper_path: all.wallpaper_path,
                    title: all.title,
                    telemetry: all.telemetry,
                    started_at: Instant::now(),
                });
            }
        }
        if !self.hold_static_sync
            && (settings.sync_windows_wallpaper || settings.sync_windows_lockscreen)
        {
            let update_lockscreen =
                key == "default" || self.workers.len() == 1 || is_primary_monitor_key(&key);
            self.static_syncer.schedule_apply(
                &key,
                sync_path,
                self.worker_exe.clone(),
                settings,
                update_lockscreen,
            );
        }
        self.restore_audio_with_monitors(settings, connected);
        Ok(())
    }

    /// Restarts one muted duplicate with sound if the worker that played its wallpaper is gone.
    pub fn restore_audio(&mut self, settings: &AppSettings) {
        self.restore_audio_with_monitors(settings, &connected_monitors());
    }

    // Keep audio handoff on the same display snapshot as the wallpaper change.
    pub(crate) fn restore_audio_with_monitors(
        &mut self,
        settings: &AppSettings,
        connected: &BTreeSet<String>,
    ) {
        if self.paused {
            return;
        }
        let orphan = self.workers.iter().find(|(_, slot)| {
            slot.audio == WorkerAudio::Duplicate
                && slot.child.is_some()
                && !self.has_sound(&slot.wallpaper_path, "")
        });
        let Some((key, slot)) = orphan else {
            return;
        };
        let (key, path, title) = (key.clone(), slot.wallpaper_path.clone(), slot.title.clone());
        let fallback;
        let connected = if connected.is_empty() {
            fallback = self.workers.keys().cloned().collect();
            &fallback
        } else {
            connected
        };
        if let Err(err) = self.apply_with_monitors(&key, path, Some(title), settings, connected) {
            tracing::warn!("could not restore the sound on {key}: {err}");
        }
    }

    /// `true` if a worker other than `except` plays the sound of `wallpaper_path`.
    fn has_sound(&self, wallpaper_path: &Path, except: &str) -> bool {
        self.workers.iter().any(|(key, slot)| {
            key != except
                && slot.audio != WorkerAudio::Duplicate
                && slot.child.is_some()
                && slot.wallpaper_path == wallpaper_path
        })
    }

    fn new_ready_event(&mut self) -> (Option<String>, Option<OwnedNamedEvent>) {
        let seq = self.next_event_seq;
        self.next_event_seq = self.next_event_seq.wrapping_add(1);
        let name = format!("Local\\frame-rust-ready-{}-{seq}", std::process::id());
        let ev = OwnedNamedEvent::create(&name);
        (ev.as_ref().map(|_| name), ev)
    }

    /// Spawns the worker of one slot, muted if its wallpaper is already heard elsewhere.
    fn start_slot(
        &mut self,
        key: &str,
        wallpaper_path: PathBuf,
        title: String,
        settings: &AppSettings,
        ready_event_name: Option<&str>,
        fade_from: Option<&Path>,
    ) -> Result<WorkerSlot, String> {
        let quiet = self.has_sound(&wallpaper_path, key);
        let (child, telemetry, audio) = self.spawn_worker_process(
            key,
            &wallpaper_path,
            settings,
            ready_event_name,
            quiet,
            fade_from,
        )?;
        Ok(WorkerSlot {
            monitor_key: key.to_string(),
            wallpaper_path,
            title,
            child: Some(child),
            telemetry,
            audio,
            #[cfg(windows)]
            ready_event: None,
            #[cfg(windows)]
            ready_signaled: true,
            #[cfg(windows)]
            announce_ready: false,
        })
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

    /// Brings back the original Windows desktop wallpaper and lock screen image.
    pub fn restore_static_wallpapers(&self) {
        self.static_syncer.schedule_restore_original();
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
        self.stop_children(false);
        self.workers.clear();
        self.paused = false;
        self.last_error = None;
        #[cfg(target_os = "linux")]
        {
            self.halted = true;
        }
    }

    /// A slot survives a worker exit, so presence alone does not mean it is running.
    #[cfg(windows)]
    pub(crate) fn display_slots(&self) -> BTreeMap<String, bool> {
        self.workers
            .iter()
            .map(|(key, slot)| (key.clone(), slot.child.is_some()))
            .collect()
    }

    /// The keys of the current worker slots; `None` after [`Self::stop`].
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn worker_keys(&self) -> Option<Vec<String>> {
        (!self.halted).then(|| self.workers.keys().cloned().collect())
    }

    /// The wallpaper of the one worker that covers all displays, if that is what runs.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn shared_wallpaper(&self) -> Option<&Path> {
        let slot = self.workers.get("default")?;
        Some(&slot.wallpaper_path)
    }

    /// Windows, Plasma and layer-shell desktops need the worker's window or surface to keep the
    /// paused frame visible. Other desktops continue to release the workers while paused.
    pub fn set_paused(&mut self, paused: bool, settings: &AppSettings) -> Result<(), String> {
        if self.paused == paused {
            return Ok(());
        }
        self.paused = paused;
        if paused {
            self.stop_children(keep_surface_on_pause());
            Ok(())
        } else {
            self.last_error = None;
            self.start_paused_slots(settings)
        }
    }

    /// Resumes the workers that kept their surface and starts one for the other slots.
    fn start_paused_slots(&mut self, settings: &AppSettings) -> Result<(), String> {
        let keys: Vec<String> = self.workers.keys().cloned().collect();
        for key in keys {
            if let Some(slot) = self.workers.get_mut(&key) {
                if send_pause(slot, false) {
                    continue;
                }
                terminate_slot(slot);
            }
            let slot = &self.workers[&key];
            let fresh = self.start_slot(
                &key,
                slot.wallpaper_path.clone(),
                slot.title.clone(),
                settings,
                None,
                None,
            )?;
            self.workers.insert(key, fresh);
        }
        Ok(())
    }

    /// Stops a single per-monitor worker if active (used when rescoping the default display).
    pub fn stop_monitor(&mut self, monitor_key: &str) {
        self.terminate_retiring_children(monitor_key);
        if let Some(mut slot) = self.workers.remove(monitor_key) {
            self.completed_network_bytes = self
                .completed_network_bytes
                .saturating_add(take_slot_bytes(&slot.telemetry));
            if let Some(child) = slot.child.take() {
                terminate_child(child);
            }
        }
    }

    /// Stops the workers showing `normalized_key` and returns their monitor keys. Other displays
    /// keep their wallpapers.
    pub fn stop_wallpaper(&mut self, normalized_key: &str) -> Vec<String> {
        let keys: Vec<String> = self
            .workers
            .iter()
            .filter(|(_, slot)| {
                frame_scene::normalize_wallpaper_key(&slot.wallpaper_path) == normalized_key
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in &keys {
            self.stop_monitor(key);
        }
        if !keys.is_empty() && self.workers.is_empty() {
            self.stop();
        }
        keys
    }

    /// Restarts all active wallpaper workers using zero-gap overlap hotswap so updated
    /// properties or settings take effect with zero desktop flash.
    pub fn reload(&mut self, settings: &AppSettings) -> Result<(), String> {
        self.reload_matching(|_| true, settings)
    }

    /// Gives the running workers the volume and mute of `settings`. As in [`Self::reload`], a
    /// worker that exited is started again, and so is one that has to be heard but was started
    /// muted, because it has not loaded its sound.
    pub fn update_sound(&mut self, settings: &AppSettings) -> Result<(), String> {
        let mut restart: Vec<(String, PathBuf, String)> = Vec::new();
        for (key, slot) in &mut self.workers {
            let goes_on = slot.child.as_mut().is_some_and(|child| match slot.audio {
                WorkerAudio::Duplicate => true,
                WorkerAudio::Muted => settings.effective_audio_for_path(&slot.wallpaper_path).1,
                WorkerAudio::Loaded => send_sound(child, &slot.wallpaper_path, settings),
            });
            if goes_on {
                continue;
            }
            if self.paused {
                // Defer a necessary restart until resume, keeping the paused frame visible.
                if let Some(child) = &mut slot.child {
                    child.stdin.take();
                }
            } else {
                restart.push((key.clone(), slot.wallpaper_path.clone(), slot.title.clone()));
            }
        }
        // They are heard until their replacement has painted.
        for old in &mut self.retiring {
            #[cfg(target_os = "linux")]
            if self
                .displaced
                .get(&old.child.id())
                .is_some_and(|d| d.audio != WorkerAudio::Loaded)
            {
                continue;
            }
            send_sound(&mut old.child, &old.wallpaper_path, settings);
        }
        for (key, path, title) in restart {
            self.apply_on_monitor(&key, path, Some(title), settings)?;
        }
        Ok(())
    }

    /// Like [`Self::update_sound`], and the running workers also follow the rules for pausing and
    /// silence, which they read from the saved settings.
    pub fn update_sound_and_rules(&mut self, settings: &AppSettings) -> Result<(), String> {
        // A retiring worker comes back if its replacement fails.
        let running = self.workers.values_mut().filter_map(|s| s.child.as_mut());
        for child in running.chain(self.retiring.iter_mut().map(|old| &mut old.child)) {
            send(child, WorkerChange::Rules);
        }
        self.update_sound(settings)
    }

    /// Asks the running video workers to play from the start. Those without a play limit, and
    /// other kinds of wallpaper, do not listen.
    #[cfg(windows)]
    pub fn replay(&self) {
        for child in self.workers.values().filter_map(|slot| slot.child.as_ref()) {
            frame_desktop_host::signal_named_event(&frame_desktop_host::replay_event_name(
                child.id(),
            ));
        }
    }

    /// Restarts only active workers whose wallpaper path matches `predicate`.
    pub fn reload_matching<F>(&mut self, predicate: F, settings: &AppSettings) -> Result<(), String>
    where
        F: Fn(&Path) -> bool,
    {
        if self.paused {
            // A settings change needs a fresh worker on resume. Closing the pipe
            // keeps the current frame on screen until then.
            for slot in self
                .workers
                .values_mut()
                .filter(|s| predicate(&s.wallpaper_path))
            {
                if let Some(child) = &mut slot.child {
                    child.stdin.take();
                }
            }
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
        self.reload_matching(
            |path| frame_scene::normalize_wallpaper_key(path) == normalized_key,
            settings,
        )
    }

    /// Returns the primary active wallpaper path, if any.
    #[must_use]
    pub fn active_path(&self) -> Option<&Path> {
        self.workers
            .get("default")
            .or_else(|| self.workers.values().next())
            .map(|s| s.wallpaper_path.as_path())
    }

    /// Returns the wallpaper with this monitor key, if one runs there.
    #[must_use]
    pub fn path_on(&self, monitor_key: &str) -> Option<&Path> {
        self.workers
            .get(monitor_key)
            .map(|s| s.wallpaper_path.as_path())
    }

    /// Returns `true` if `path` is currently assigned to any running or paused worker.
    #[must_use]
    pub fn has_active_path(&self, normalized_key: &str) -> bool {
        self.workers
            .values()
            .any(|s| frame_scene::normalize_wallpaper_key(&s.wallpaper_path) == normalized_key)
    }

    /// Workers that keep their surface while paused still hold memory.
    pub(crate) fn has_live_workers(&self) -> bool {
        self.workers.values().any(|slot| slot.child.is_some())
    }

    /// Returns whether manual pause is enabled.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// The failure the status currently reports.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub(crate) fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Rewords or clears the reported failure.
    #[cfg(target_os = "linux")]
    pub(crate) fn set_last_error(&mut self, message: Option<String>) {
        self.last_error = message;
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

    /// Returns `true` while any active worker has not yet signaled frame-1 readiness.
    #[must_use]
    pub fn has_pending_ready(&self) -> bool {
        #[cfg(windows)]
        return self
            .workers
            .values()
            .any(|s| s.child.is_some() && !s.ready_signaled);
        #[cfg(target_os = "linux")]
        false
    }

    /// Drains titles of workers that finished presenting frame 1 since the last check (#86).
    pub fn take_ready_titles(&mut self) -> Vec<String> {
        #[cfg(windows)]
        return std::mem::take(&mut self.ready_titles);
        #[cfg(target_os = "linux")]
        Vec::new()
    }

    /// Holds the static desktop and lock screen pictures while a wallpaper is only tried.
    pub fn set_hold_static_sync(&mut self, hold: bool) {
        self.hold_static_sync = hold;
    }

    /// Polls liveness of all active worker children and retires overlap-hotswap workers once the
    /// replacement signals readiness; returns `true` if any active worker exited.
    #[cfg(target_os = "linux")]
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
                    if exit.success() {
                        tracing::info!(monitor = %slot.monitor_key, "wallpaper worker exited");
                    } else {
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
        #[cfg(target_os = "linux")]
        self.restore_displaced();
        self.poll_retiring();
        changed
    }

    /// Polls liveness and frame-1 readiness of all active worker children, retiring overlap-hotswap
    /// workers once their replacement signals readiness (or restoring a displaced worker if the
    /// replacement crashes before frame 1, #86). Returns `true` if any state changed.
    #[cfg(windows)]
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut failed_before_ready: Vec<String> = Vec::new();
        for (mon_key, slot) in &mut self.workers {
            let Some(child) = slot.child.as_mut() else {
                continue;
            };
            if !slot.ready_signaled
                && slot
                    .ready_event
                    .as_ref()
                    .is_some_and(OwnedNamedEvent::is_signaled)
            {
                slot.ready_signaled = true;
                slot.ready_event = None;
                if slot.announce_ready {
                    slot.announce_ready = false;
                    self.ready_titles.push(slot.title.clone());
                }
                changed = true;
            }
            match child.try_wait() {
                Ok(Some(exit)) => {
                    slot.child = None;
                    slot.ready_event = None;
                    self.completed_network_bytes = self
                        .completed_network_bytes
                        .saturating_add(take_slot_bytes(&slot.telemetry));
                    if exit.success() {
                        tracing::info!(monitor = %slot.monitor_key, "wallpaper worker exited");
                    } else {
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
                        if !slot.ready_signaled {
                            failed_before_ready.push(mon_key.clone());
                        }
                    }
                    changed = true;
                }
                Ok(None) => {}
                Err(e) => {
                    slot.child = None;
                    slot.ready_event = None;
                    self.last_error = Some(format!("Failed to poll worker process: {e}"));
                    if !slot.ready_signaled {
                        failed_before_ready.push(mon_key.clone());
                    }
                    changed = true;
                }
            }
        }
        // Roll back to the still-running previous worker if the replacement crashed before frame 1.
        for key in failed_before_ready {
            self.roll_back(&key);
        }
        self.poll_retiring();
        changed
    }

    /// Brings back the worker that `key`'s failed replacement was taking over from, including a
    /// split all-displays worker, whose other replacements then stop again.
    #[cfg(windows)]
    fn roll_back(&mut self, key: &str) {
        let Some(pos) = self
            .retiring
            .iter()
            .position(|r| r.monitor_key == key || r.heirs.iter().any(|heir| heir == key))
        else {
            return;
        };
        let mut prev = self.retiring.swap_remove(pos);
        if !matches!(prev.child.try_wait(), Ok(None)) {
            return;
        }
        tracing::warn!(
            monitor = %key,
            restored = %prev.title,
            "replacement worker failed before frame 1; restoring previous wallpaper worker"
        );
        for heir in &prev.heirs {
            if let Some(mut slot) = self.workers.remove(heir) {
                terminate_slot(&mut slot);
            }
        }
        self.workers.insert(
            prev.monitor_key.clone(),
            WorkerSlot {
                monitor_key: prev.monitor_key,
                wallpaper_path: prev.wallpaper_path,
                title: prev.title,
                child: Some(prev.child),
                telemetry: prev.telemetry,
                audio: WorkerAudio::Loaded,
                ready_event: None,
                ready_signaled: true,
                announce_ready: false,
            },
        );
    }

    #[cfg(windows)]
    fn poll_retiring(&mut self) {
        let mut idx = 0;
        while idx < self.retiring.len() {
            let r = &mut self.retiring[idx];
            let gone = |key: &str| self.workers.get(key).is_none_or(|s| s.child.is_none());
            let painted = |key: &str| {
                self.workers.get(key).is_some_and(|s| {
                    s.ready_signaled
                        || s.ready_event
                            .as_ref()
                            .is_some_and(OwnedNamedEvent::is_signaled)
                })
            };
            // A split all-displays worker waits for every monitor that takes over from it.
            let done = if r.heirs.is_empty() {
                gone(&r.monitor_key) || painted(&r.monitor_key)
            } else {
                r.heirs.iter().all(|key| gone(key) || painted(key))
            };
            let timed_out = r.started_at.elapsed() >= RETIRING_WORKER_MAX_WAIT;
            let already_exited = matches!(r.child.try_wait(), Ok(Some(_)) | Err(_));
            if already_exited || done || timed_out {
                let retired = self.retiring.swap_remove(idx);
                if !already_exited {
                    terminate_child(retired.child);
                }
            } else {
                idx += 1;
            }
        }
    }

    /// Records the workers that applying to `key` is about to displace.
    #[cfg(target_os = "linux")]
    fn remember_displaced(&mut self, key: &str) {
        let retiring: BTreeSet<u32> = self.retiring.iter().map(|r| r.child.id()).collect();
        self.displaced.retain(|pid, _| retiring.contains(pid));
        for (slot_key, slot) in &self.workers {
            if (key == "default" || slot_key == "default" || slot_key == key)
                && let Some(child) = &slot.child
            {
                self.displaced.insert(
                    child.id(),
                    Displaced {
                        slot_key: slot_key.clone(),
                        wallpaper_path: slot.wallpaper_path.clone(),
                        title: slot.title.clone(),
                        telemetry: Arc::clone(&slot.telemetry),
                        audio: slot.audio,
                    },
                );
            }
        }
    }

    /// Puts a split all-displays worker back when one of its replacements exited before
    /// signalling ready.
    #[cfg(target_os = "linux")]
    fn restore_split(&mut self) {
        let failed = self.retiring.iter().position(|r| {
            r.heirs.iter().any(|(key, event)| {
                event.as_ref().is_some_and(|e| !e.is_signaled())
                    && self.workers.get(key).is_some_and(|s| s.child.is_none())
            })
        });
        let Some(mut old) = failed.map(|i| self.retiring.remove(i)) else {
            return;
        };
        if !matches!(old.child.try_wait(), Ok(None)) {
            return;
        }
        let Some(d) = self.displaced.remove(&old.child.id()) else {
            terminate_child(old.child);
            return;
        };
        for (key, _) in &old.heirs {
            if let Some(mut slot) = self.workers.remove(key) {
                terminate_slot(&mut slot);
            }
        }
        self.workers.insert(
            d.slot_key.clone(),
            WorkerSlot {
                monitor_key: d.slot_key,
                wallpaper_path: d.wallpaper_path,
                title: d.title,
                child: Some(old.child),
                telemetry: d.telemetry,
                audio: d.audio,
            },
        );
    }

    /// Keeps the previous wallpaper when its replacement exited before signalling ready.
    #[cfg(target_os = "linux")]
    fn restore_displaced(&mut self) {
        // A slot without a child while its old worker still waits for the ready event means the
        // replacement exited; only failures leave `last_error` set.
        if self.last_error.is_none() {
            return;
        }
        self.restore_split();
        let failed: Vec<String> = self
            .retiring
            .iter()
            .filter(|r| r.ready_event.as_ref().is_some_and(|e| !e.is_signaled()))
            .filter(|r| {
                self.workers
                    .get(&r.monitor_key)
                    .is_some_and(|s| s.child.is_none())
            })
            .map(|r| r.monitor_key.clone())
            .collect();
        for key in failed {
            let old: Vec<RetiringWorker> = self
                .retiring
                .extract_if(.., |r| r.monitor_key == key)
                .collect();
            self.workers.remove(&key);
            for mut r in old {
                if matches!(r.child.try_wait(), Ok(None))
                    && let Some(d) = self.displaced.remove(&r.child.id())
                {
                    self.workers.insert(
                        d.slot_key.clone(),
                        WorkerSlot {
                            monitor_key: d.slot_key,
                            wallpaper_path: d.wallpaper_path,
                            title: d.title,
                            child: Some(r.child),
                            telemetry: d.telemetry,
                            audio: d.audio,
                        },
                    );
                } else {
                    terminate_child(r.child);
                }
            }
        }
    }

    /// What runs now, for [`Self::restore`].
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let slots: Vec<Slot> = self
            .workers
            .iter()
            .filter(|(_, s)| self.paused || s.child.is_some())
            .map(|(key, s)| Slot {
                key: key.clone(),
                path: s.wallpaper_path.clone(),
                title: s.title.clone(),
            })
            .collect();
        #[cfg(target_os = "linux")]
        let halted = self.halted;
        #[cfg(windows)]
        let halted = self.workers.is_empty();
        Snapshot {
            halted: halted && slots.is_empty(),
            paused: self.paused,
            slots,
        }
    }

    /// `true` while a worker shows `wallpaper_path`.
    #[must_use]
    pub fn has_live(&self, wallpaper_path: &Path) -> bool {
        self.workers
            .values()
            .any(|s| s.child.is_some() && s.wallpaper_path == wallpaper_path)
    }

    /// Makes the workers show `snapshot` again without touching the saved settings.
    pub fn restore(&mut self, snapshot: &Snapshot, settings: &AppSettings) -> Result<(), String> {
        let connected = connected_monitors();
        self.restore_with_monitors(snapshot, settings, &connected)
    }

    fn restore_with_monitors(
        &mut self,
        snapshot: &Snapshot,
        settings: &AppSettings,
        connected: &BTreeSet<String>,
    ) -> Result<(), String> {
        let running = self
            .workers
            .iter()
            .filter(|(_, s)| s.child.is_some())
            .map(|(key, s)| (key.clone(), s.wallpaper_path.clone()))
            .collect();
        let plan = plan_restore(&running, &snapshot.slots, connected);
        self.last_error = None;
        self.paused = snapshot.paused;
        #[cfg(target_os = "linux")]
        {
            self.halted = snapshot.halted;
            // The wallpaper being left must not come back if a restarted worker fails.
            self.displaced.clear();
        }
        if snapshot.paused || snapshot.slots.is_empty() {
            self.stop_children(false);
            self.workers = plan
                .start
                .into_iter()
                .map(|s| {
                    let slot = WorkerSlot {
                        monitor_key: s.key.clone(),
                        wallpaper_path: s.path,
                        title: s.title,
                        child: None,
                        telemetry: Arc::default(),
                        audio: WorkerAudio::Loaded,
                        #[cfg(windows)]
                        ready_event: None,
                        #[cfg(windows)]
                        ready_signaled: true,
                        #[cfg(windows)]
                        announce_ready: false,
                    };
                    (s.key, slot)
                })
                .collect();
            return Ok(());
        }

        #[cfg(target_os = "linux")]
        let result = {
            self.terminate_retiring_children("default");
            let mut old: Vec<(String, Child, PathBuf)> = Vec::new();
            for (key, mut slot) in std::mem::take(&mut self.workers) {
                if plan.keep.contains(&key) {
                    self.workers.insert(key, slot);
                    continue;
                }
                self.completed_network_bytes = self
                    .completed_network_bytes
                    .saturating_add(take_slot_bytes(&slot.telemetry));
                if let Some(child) = slot.child.take() {
                    old.push((key, child, slot.wallpaper_path));
                }
            }

            // As in a change of wallpaper, the old workers stay until the new ones have painted.
            let mut started: Vec<(String, Option<OwnedNamedEvent>)> = Vec::new();
            let mut result = Ok(());
            for s in plan.start {
                let (event_name, event) = if old.is_empty() {
                    (None, None)
                } else {
                    self.new_ready_event()
                };
                match self.start_slot(
                    &s.key,
                    s.path,
                    s.title,
                    settings,
                    event_name.as_deref(),
                    None,
                ) {
                    Ok(slot) => {
                        self.workers.insert(s.key.clone(), slot);
                        started.push((s.key, event));
                    }
                    Err(err) => result = Err(err),
                }
            }
            let to_all = started.iter().any(|(key, _)| key == "default");
            for (key, child, wallpaper_path) in old {
                let mut retiring = RetiringWorker {
                    child,
                    wallpaper_path,
                    monitor_key: key,
                    ready_event: None,
                    heirs: Vec::new(),
                    painted_at: None,
                    started_at: Instant::now(),
                };
                if to_all {
                    retiring.monitor_key = "default".to_string();
                    retiring.ready_event = started[0].1.take();
                } else if retiring.monitor_key == "default" {
                    retiring.heirs = std::mem::take(&mut started);
                } else if let Some((_, event)) = started
                    .iter_mut()
                    .find(|(key, _)| *key == retiring.monitor_key)
                {
                    retiring.ready_event = event.take();
                } else {
                    terminate_child(retiring.child);
                    continue;
                }
                self.retiring.push(retiring);
            }
            result
        };
        // As in a change of wallpaper, the old workers stay until the new ones have painted.
        #[cfg(windows)]
        let result = {
            self.terminate_retiring_children("default");
            let mut old: Vec<WorkerSlot> = Vec::new();
            for (key, slot) in std::mem::take(&mut self.workers) {
                if plan.keep.contains(&key) {
                    self.workers.insert(key, slot);
                    continue;
                }
                self.completed_network_bytes = self
                    .completed_network_bytes
                    .saturating_add(take_slot_bytes(&slot.telemetry));
                if slot.child.is_some() {
                    old.push(slot);
                }
            }
            let mut started: Vec<String> = Vec::new();
            let mut result = Ok(());
            for s in plan.start {
                let (event_name, event) = self.new_ready_event();
                match self.start_slot(
                    &s.key,
                    s.path,
                    s.title,
                    settings,
                    event_name.as_deref(),
                    None,
                ) {
                    Ok(mut slot) => {
                        slot.expect_first_frame(event, false);
                        self.workers.insert(s.key.clone(), slot);
                        started.push(s.key);
                    }
                    Err(err) => result = Err(err),
                }
            }
            let to_all = started.iter().any(|key| key == "default");
            for slot in old {
                let Some(mut child) = slot.child else {
                    continue;
                };
                let mut key = slot.monitor_key;
                let mut heirs = Vec::new();
                if to_all {
                    key = "default".to_string();
                } else if key == "default" {
                    heirs = std::mem::take(&mut started);
                } else if !started.contains(&key) {
                    let _ = child.kill();
                    let _ = child.wait();
                    continue;
                }
                self.retiring.push(RetiringWorker {
                    child,
                    monitor_key: key,
                    heirs,
                    wallpaper_path: slot.wallpaper_path,
                    title: slot.title,
                    telemetry: slot.telemetry,
                    started_at: Instant::now(),
                });
            }
            result
        };
        self.restore_audio_with_monitors(settings, connected);
        result
    }

    /// Drops the slots of workers that exited, so a reload does not start them again.
    #[cfg(target_os = "linux")]
    pub fn forget_exited(&mut self) {
        self.workers.retain(|_, slot| slot.child.is_some());
    }

    #[cfg(target_os = "linux")]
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
            let gone = |key: &str| self.workers.get(key).is_none_or(|s| s.child.is_none());
            let replacement_gone = r.heirs.is_empty() && gone(&r.monitor_key);
            let split = !r.heirs.is_empty();
            // An heir given another wallpaper before it painted never signals; the one after it did.
            r.heirs.retain(|(key, _)| !ready_keys.contains(key));
            // Every heir has to be done: painted, or no longer running.
            let heirs_ready = split
                && r.heirs.iter().all(|(key, event)| {
                    gone(key) || event.as_ref().is_some_and(OwnedNamedEvent::is_signaled)
                });
            let timed_out = r.started_at.elapsed() >= RETIRING_WORKER_MAX_WAIT;
            let already_exited = matches!(r.child.try_wait(), Ok(Some(_)) | Err(_));
            let ready = ready_keys.contains(&r.monitor_key);
            if ready || heirs_ready {
                r.painted_at.get_or_insert_with(Instant::now);
            }
            let covered = r.painted_at.is_some_and(|at| at.elapsed() >= self.entrance);
            if already_exited || covered || replacement_gone || timed_out {
                let retired = self.retiring.swap_remove(idx);
                if !already_exited {
                    terminate_child(retired.child);
                }
            } else {
                idx += 1;
            }
        }
    }

    /// Queries the memory (PSS) of all running workers and their helper processes in MiB.
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn worker_memory_mb(&self) -> Option<f32> {
        let pids: Vec<u32> = self
            .workers
            .values()
            .filter_map(|slot| slot.child.as_ref().map(Child::id))
            .collect();
        if pids.is_empty() {
            return None;
        }
        tree_memory_mb(&pids)
    }

    /// Processor time that the running workers have used so far.
    #[cfg(windows)]
    #[must_use]
    pub fn worker_cpu_time(&self) -> std::time::Duration {
        let mut ticks = 0u64;
        for child in self.workers.values().filter_map(|slot| slot.child.as_ref()) {
            let mut times = [windows::Win32::Foundation::FILETIME::default(); 4];
            let [created, ended, kernel, user] = &mut times;
            // SAFETY: a live child process handle and four structures to fill.
            let read = unsafe {
                windows::Win32::System::Threading::GetProcessTimes(
                    HANDLE(child.as_raw_handle()),
                    created,
                    ended,
                    kernel,
                    user,
                )
            };
            if read.is_ok() {
                for t in [kernel, user] {
                    ticks += u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
                }
            }
        }
        std::time::Duration::from_nanos(ticks * 100)
    }

    /// Queries total live Working Set memory across all running workers in MiB.
    #[cfg(windows)]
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
        any.then_some((total_bytes as f32) / (1024.0 * 1024.0))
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
            playing_paths: self
                .workers
                .values()
                .filter(|s| s.child.is_some())
                .map(|s| s.wallpaper_path.to_string_lossy().into_owned())
                .collect(),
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
        quiet: bool,
        fade_from: Option<&Path>,
    ) -> Result<(Child, SharedTelemetry, WorkerAudio), String> {
        if !self.worker_exe.is_file() {
            let msg = format!(
                "Wallpaper worker `{}` not found. Build workspace with `cargo build --release -p frame-tools -p frame-ui`.",
                self.worker_exe.display()
            );
            self.last_error = Some(msg.clone());
            return Err(msg);
        }

        let (effective_volume, effective_muted) = settings.effective_audio_for_path(wallpaper_path);
        let audio = if quiet {
            WorkerAudio::Duplicate
        } else if effective_muted {
            WorkerAudio::Muted
        } else {
            WorkerAudio::Loaded
        };
        let audible = audio == WorkerAudio::Loaded;
        let mut cmd = Command::new(&self.worker_exe);
        // Keep the title compatible with older Plasma plugins. Only the private
        // compositor interprets this app id as a request to fade in a replacement.
        #[cfg(target_os = "linux")]
        if settings.smooth_transition && frame_desktop_host::DesktopHost::is_plasma_session() {
            cmd.env("FRAME_PLASMA_APP_ID", "io.github.frame_rust.Wallpaper.Fade");
        }
        cmd.arg("run-wallpaper")
            .arg(wallpaper_path)
            .arg("--no-tray")
            .arg("--fps")
            .arg(settings.target_fps.to_string())
            .arg("--volume")
            .arg(effective_volume.to_string());
        cmd.args(display_args(monitor_key));
        if monitor_key == "default" && settings.display_mode.eq_ignore_ascii_case("span") {
            #[cfg(windows)]
            cmd.arg("--span");
            #[cfg(target_os = "linux")]
            tracing::warn!("span mode is not supported on Linux; showing a copy per monitor");
        }
        if let Some(ev_name) = ready_event_name {
            cmd.arg("--ready-event").arg(ev_name);
        }
        if let Some(dir) = fade_from {
            cmd.arg("--fade-from").arg(dir);
        }
        cmd.arg(if audible { "--unmute" } else { "--mute" })
            .arg(LIVE_CHANGES_FLAG);
        if let Some(music) = settings.audio_override_for_path(wallpaper_path).music_path
            && music.is_file()
        {
            cmd.arg("--music")
                .arg(music)
                .arg("--music-volume")
                .arg(effective_volume.to_string());
        }
        if settings.high_perf_gpu {
            cmd.arg("--high-perf");
        }
        if let Some(we_assets) = &settings.we_assets_override {
            cmd.arg("--we-assets").arg(we_assets);
        }
        if frame_scene::is_music_wallpaper_dir(wallpaper_path) {
            if let Some(background) = settings
                .music
                .background_wallpaper_path
                .as_deref()
                .filter(|path| !path.trim().is_empty())
            {
                cmd.arg("--music-background-wallpaper").arg(background);
            }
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
            if settings.music.fetch_hd_covers {
                cmd.arg("--fetch-hd-covers");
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
        cmd.stdin(Stdio::piped())
            .stdout(if is_stream {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stderr(stderr_stdio);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        #[cfg(target_os = "linux")]
        die_with_parent(&mut cmd);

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
        Ok((child, telemetry, audio))
    }

    /// Kills retiring workers that overlap `monitor_key` (`"default"` overlaps every display).
    /// A split all-displays worker stays for its other monitors.
    fn terminate_retiring_children(&mut self, monitor_key: &str) {
        for r in self.retiring.extract_if(.., |r| {
            monitor_key == "default"
                || (r.heirs.is_empty()
                    && (r.monitor_key == "default" || r.monitor_key == monitor_key))
        }) {
            terminate_child(r.child);
        }
    }

    fn stop_children(&mut self, pause: bool) {
        self.terminate_retiring_children("default");
        let mut flushed: u64 = 0;
        for slot in self.workers.values_mut() {
            if pause && send_pause(slot, true) {
                continue;
            }
            flushed = flushed.saturating_add(take_slot_bytes(&slot.telemetry));
            terminate_slot(slot);
        }
        self.completed_network_bytes = self.completed_network_bytes.saturating_add(flushed);
    }
}

/// Connector names (Linux) or device names (Windows) of the attached monitors; empty when they
/// cannot be listed.
pub(crate) fn connected_monitors() -> BTreeSet<String> {
    frame_desktop_host::enumerate_monitors()
        .map(|ms| ms.into_iter().map(|m| m.device_name).collect())
        .unwrap_or_default()
}

/// Tells a running worker how loud its wallpaper is to be. `false` if it cannot do that.
fn send_sound(child: &mut Child, wallpaper_path: &Path, settings: &AppSettings) -> bool {
    let (volume, muted) = settings.effective_audio_for_path(wallpaper_path);
    send(child, WorkerChange::Sound(WallpaperSound { volume, muted }))
}

/// `false` if the worker exited or is to be started again when the wallpapers resume.
fn send(child: &mut Child, change: WorkerChange) -> bool {
    child
        .stdin
        .as_mut()
        .is_some_and(|stdin| change.send(stdin).is_ok())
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

/// The `run-wallpaper` arguments that say which displays a worker covers. `"default"` means all of
/// them; without saying so the worker would narrow it to the default display.
fn display_args(monitor_key: &str) -> Vec<&str> {
    if monitor_key == "default" {
        vec!["--all-displays"]
    } else {
        vec!["--monitor", monitor_key]
    }
}

fn read_last_worker_error_line() -> Option<String> {
    let text = std::fs::read_to_string(worker_stderr_log_path()).ok()?;
    text.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|line| {
            let trimmed = line.strip_prefix("Error:").unwrap_or(line).trim();
            shorten_error_line(trimmed)
        })
}

/// Cuts an error line longer than 160 bytes to at most 157, never inside a character.
fn shorten_error_line(line: &str) -> String {
    if line.len() <= 160 {
        return line.to_string();
    }
    let end = (0..=157).rfind(|&i| line.is_char_boundary(i)).unwrap_or(0);
    format!("{}…", &line[..end])
}

fn keep_surface_on_pause() -> bool {
    #[cfg(target_os = "linux")]
    return frame_desktop_host::DesktopHost::paused_wallpaper_needs_surface();
    // Windows' own picture would show instead, which is another one.
    #[cfg(windows)]
    true
}

// Never let a stalled renderer block the UI.
fn send_pause(slot: &mut WorkerSlot, paused: bool) -> bool {
    let Some(pipe) = slot.child.as_mut().and_then(|child| child.stdin.as_mut()) else {
        return false;
    };
    #[cfg(target_os = "linux")]
    if rustix::io::ioctl_fionbio(&*pipe, true).is_err() {
        return false;
    }
    WorkerChange::Pause(paused).send(pipe).is_ok()
}

fn terminate_slot(slot: &mut WorkerSlot) {
    #[cfg(windows)]
    {
        slot.ready_event = None;
    }
    if let Some(child) = slot.child.take() {
        terminate_child(child);
    }
}

/// Stops a worker and reaps it.
#[cfg(windows)]
fn terminate_child(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
impl WorkerSlot {
    /// Marks the worker as not yet on screen; `announce` asks for an "Applied" message.
    fn expect_first_frame(&mut self, event: Option<OwnedNamedEvent>, announce: bool) {
        self.ready_signaled = event.is_none();
        self.ready_event = event;
        self.announce_ready = announce;
    }
}

/// Saves the pictures of the wallpaper windows of `slots` for the next worker to fade from, and
/// returns their folder. `None` when there is nothing to show.
#[cfg(windows)]
fn keep_pictures<'a>(slots: impl Iterator<Item = &'a WorkerSlot>) -> Option<PathBuf> {
    let dir = std::env::temp_dir().join(format!("frame-rust-transition-{}", std::process::id()));
    let mut kept = false;
    for child in slots.filter_map(|slot| slot.child.as_ref()) {
        for picture in frame_desktop_host::transition::capture_wallpaper_windows(child.id()) {
            match picture.save(&dir) {
                Ok(()) => kept = true,
                Err(err) => tracing::warn!("no transition for {}: {err}", picture.monitor),
            }
        }
    }
    kept.then_some(dir)
}

/// Returns `true` when `path` resolves to a `libmpv` video or stream wallpaper (excluding static
/// images and GIFs handled by the built-in media view). Used to avoid overlapping two concurrent
/// `libmpv` `d3d11-flip` swapchains on the same monitor HWND (#91).
#[cfg(windows)]
fn is_mpv_video_wallpaper(path: &Path) -> bool {
    fn is_video_ext(p: &Path) -> bool {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "wmv"
            )
        })
    }

    if frame_scene::is_stream_wallpaper_dir(path)
        || path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(frame_scene::STREAM_MANIFEST_FILE))
    {
        return true;
    }
    if path.is_file() {
        return is_video_ext(path);
    }
    if path.is_dir() {
        if let Some(proj) = frame_scene::WallpaperProject::load_or_infer_from_dir(path) {
            if proj.wallpaper_type() == frame_scene::WallpaperType::Video {
                return proj
                    .resolve_entry_path(path)
                    .map(|p| is_video_ext(&p))
                    .unwrap_or(true);
            }
            return false;
        }
        return std::fs::read_dir(path)
            .ok()
            .is_some_and(|rd| rd.flatten().any(|e| is_video_ext(&e.path())));
    }
    is_video_ext(path)
}

impl Default for WallpaperSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WallpaperSupervisor {
    fn drop(&mut self) {
        self.stop_children(false);
        // Exiting first would cut the workers' clean shutdown short.
        #[cfg(target_os = "linux")]
        wait_for_stopping_workers();
    }
}

/// Resolves `frame-tools.exe` beside the current executable (with workspace target fallbacks).
#[cfg(windows)]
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

/// Resolves `frame-tools` beside the current executable or on the system (never the working
/// directory).
#[cfg(target_os = "linux")]
#[must_use]
pub fn resolve_worker_executable() -> PathBuf {
    crate::linux::process::resolve_worker_executable()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_for_all_displays_says_so() {
        assert_eq!(display_args("default"), ["--all-displays"]);
        assert_eq!(display_args("DP-2"), ["--monitor", "DP-2"]);
    }

    #[test]
    fn long_error_lines_are_cut_at_a_character_boundary() {
        assert_eq!(shorten_error_line("short"), "short");
        let ascii = "a".repeat(200);
        assert_eq!(shorten_error_line(&ascii), format!("{}…", &ascii[..157]));
        // Byte 157 falls inside the two-byte letter.
        let cyrillic = "ы".repeat(100);
        assert_eq!(
            shorten_error_line(&cyrillic),
            format!("{}…", "ы".repeat(78))
        );
    }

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

    #[cfg(target_os = "linux")]
    fn idle_child() -> Child {
        Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("spawn idle child")
    }

    #[cfg(windows)]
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
                    audio: WorkerAudio::Loaded,
                    #[cfg(windows)]
                    ready_event: None,
                    #[cfg(windows)]
                    ready_signaled: false,
                    #[cfg(windows)]
                    announce_ready: true,
                },
            );
            // Short: on Linux the name ends up in a socket path, which holds 107 bytes.
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("Local\\fr-test-{}-{n}", std::process::id());
            #[cfg(windows)]
            {
                let slot = sup.workers.get_mut(*key).expect("slot");
                slot.title = format!("New {key}");
                slot.ready_event = OwnedNamedEvent::create(&name);
            }
            sup.retiring.push(RetiringWorker {
                child: idle_child(),
                monitor_key: key.to_string(),
                #[cfg(target_os = "linux")]
                ready_event: OwnedNamedEvent::create(&name),
                heirs: Vec::new(),
                wallpaper_path: PathBuf::from(format!("old-{key}")),
                #[cfg(windows)]
                title: format!("Old {key}"),
                #[cfg(windows)]
                telemetry: Arc::default(),
                #[cfg(target_os = "linux")]
                painted_at: None,
                started_at: Instant::now(),
            });
        }
        sup
    }

    #[test]
    fn only_wallpapers_with_a_live_worker_count_as_playing() {
        let mut sup = WallpaperSupervisor::new();
        for (key, child) in [("one", Some(idle_child())), ("two", None)] {
            sup.workers.insert(
                key.to_string(),
                WorkerSlot {
                    monitor_key: key.to_string(),
                    wallpaper_path: PathBuf::from(key),
                    title: String::new(),
                    child,
                    telemetry: Arc::new(Mutex::new(None)),
                    audio: WorkerAudio::Loaded,
                    #[cfg(windows)]
                    ready_event: None,
                    #[cfg(windows)]
                    ready_signaled: true,
                    #[cfg(windows)]
                    announce_ready: false,
                },
            );
        }
        sup.last_error = Some("two failed".to_string());

        let status = sup.status(&AppSettings::default());

        assert_eq!(status.playing_paths, ["one"]);
        sup.stop();
    }

    /// A worker that writes down what the manager tells it; read it with [`told`].
    #[cfg(target_os = "linux")]
    fn listening_child() -> Child {
        Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn cat")
    }

    #[cfg(target_os = "linux")]
    fn told(child: &mut Child) -> Vec<WorkerChange> {
        drop(child.stdin.take());
        BufReader::new(child.stdout.take().expect("stdout"))
            .lines()
            .map(|line| WorkerChange::parse_line(line.expect("line").as_bytes()).expect("change"))
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_running_worker_is_told_its_volume_mute_and_rules() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        let mut settings = AppSettings::default();
        for (key, audio) in [("D1", WorkerAudio::Loaded), ("D2", WorkerAudio::Duplicate)] {
            let slot = sup.workers.get_mut(key).expect("slot");
            slot.child = Some(listening_child());
            slot.wallpaper_path = "/a".into();
            slot.audio = audio;
        }
        sup.retiring[0].child = listening_child();
        settings.set_audio_override_for_path(Path::new("/a"), false, Some(30));
        settings.master_volume = 70;
        sup.update_sound(&settings).expect("volume");
        settings.muted = true;
        sup.update_sound(&settings).expect("mute");
        sup.update_sound_and_rules(&settings).expect("rules");

        let sound = |volume, muted| WorkerChange::Sound(WallpaperSound { volume, muted });
        let mut heard = |key: &str| {
            told(
                sup.workers
                    .get_mut(key)
                    .and_then(|s| s.child.as_mut())
                    .expect("child"),
            )
        };
        let rules = WorkerChange::Rules;
        assert_eq!(
            heard("D1"),
            [sound(30, false), sound(30, true), rules, sound(30, true)]
        );
        // Another display plays its sound.
        assert_eq!(heard("D2"), [rules]);
        // Still heard until its replacement has painted.
        assert_eq!(
            told(&mut sup.retiring[0].child),
            [sound(70, false), sound(70, true), rules, sound(70, true)]
        );
        sup.stop();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_worker_without_its_sound_or_that_exited_is_started_again() {
        // Without a display no monitor is listed, so every saved key is applied as it is.
        if !connected_monitors().is_empty() {
            return;
        }
        let mut sup = WallpaperSupervisor::new();
        sup.worker_exe = PathBuf::from("/usr/bin/true");
        let mut settings = AppSettings {
            muted: true,
            ..AppSettings::default()
        };
        sup.apply_with_monitors("default", "/a".into(), None, &settings, &three())
            .expect("apply");
        let worker = |sup: &WallpaperSupervisor| {
            let child = sup.workers["default"].child.as_ref().expect("child");
            (child.id(), child.stdin.is_some())
        };
        let muted = worker(&sup);
        assert!(muted.1, "it is told new rules");
        settings.master_volume = 20;
        sup.update_sound(&settings).expect("still muted");
        assert_eq!(worker(&sup), muted);

        settings.muted = false;
        sup.update_sound(&settings).expect("unmute");
        let heard = worker(&sup);
        assert_ne!(heard.0, muted.0);
        assert!(heard.1);

        // One that exited comes back, but not while the wallpapers are paused.
        sup.workers.get_mut("default").expect("slot").child = None;
        sup.paused = true;
        sup.update_sound(&settings).expect("paused");
        assert!(sup.workers["default"].child.is_none());
        sup.paused = false;
        sup.update_sound(&settings).expect("exited");
        assert_ne!(worker(&sup).0, heard.0);
    }

    fn retiring_keys(sup: &WallpaperSupervisor) -> Vec<&str> {
        sup.retiring
            .iter()
            .map(|r| r.monitor_key.as_str())
            .collect()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ready_signal_retires_only_its_own_display() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        let name = format!("Local\\fr-test-ready-{}", std::process::id());
        sup.retiring[0].ready_event = OwnedNamedEvent::create(&name);
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D1", "D2"]);
        frame_desktop_host::signal_named_event(&name);
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D2"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_replacement_keeps_the_previous_wallpaper() {
        let mut sup = supervisor_mid_handoff(&["D1"]);
        let old = sup.retiring[0].child.id();
        sup.displaced.insert(
            old,
            Displaced {
                slot_key: "D1".into(),
                wallpaper_path: PathBuf::from("/old"),
                title: "old".into(),
                telemetry: Arc::default(),
                audio: WorkerAudio::Loaded,
            },
        );
        sup.workers.get_mut("D1").expect("slot").child =
            Some(Command::new("false").spawn().expect("spawn false"));
        for _ in 0..100 {
            thread::sleep(Duration::from_millis(10));
            if sup.poll() {
                break;
            }
        }
        assert!(sup.retiring.is_empty());
        assert_eq!(sup.active_path(), Some(Path::new("/old")));
        assert_eq!(sup.workers["D1"].child.as_ref().map(Child::id), Some(old));
        assert!(sup.last_error.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn ready_signal_retires_only_its_own_display_and_reports_ready_title() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        assert!(!sup.poll());
        assert_eq!(retiring_keys(&sup), ["D1", "D2"]);
        assert!(sup.take_ready_titles().is_empty());

        let event = sup.workers["D1"].ready_event.as_ref().expect("event").0;
        // SAFETY: `event` is a live event handle owned by `sup.workers["D1"]`.
        unsafe { windows::Win32::System::Threading::SetEvent(event) }.expect("signal");
        assert!(sup.poll());
        assert_eq!(retiring_keys(&sup), ["D2"]);
        assert_eq!(sup.take_ready_titles(), ["New D1"]);
    }

    #[cfg(windows)]
    #[test]
    fn retiring_worker_stays_alive_past_12s_while_replacement_is_still_loading() {
        let mut sup = supervisor_mid_handoff(&["D1"]);
        sup.retiring[0].started_at = Instant::now() - Duration::from_secs(20);
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["D1"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_split_waits_for_every_monitor_and_rolls_back_if_one_fails() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        sup.terminate_retiring_children("default");
        sup.retiring.push(RetiringWorker {
            child: idle_child(),
            monitor_key: "default".to_string(),
            heirs: vec!["D1".to_string(), "D2".to_string()],
            wallpaper_path: PathBuf::from("old-all"),
            title: "Old all".to_string(),
            telemetry: Arc::default(),
            started_at: Instant::now(),
        });
        let event = sup.workers["D1"].ready_event.as_ref().expect("event").0;
        // SAFETY: `event` is a live event handle owned by `sup.workers["D1"]`.
        unsafe { windows::Win32::System::Threading::SetEvent(event) }.expect("signal");
        sup.poll();
        assert_eq!(retiring_keys(&sup), ["default"]);

        sup.roll_back("D2");
        assert!(sup.retiring.is_empty());
        assert_eq!(sup.workers.keys().collect::<Vec<_>>(), ["default"]);
        assert_eq!(
            sup.workers["default"].wallpaper_path,
            PathBuf::from("old-all")
        );
        sup.stop();
    }

    #[cfg(windows)]
    #[test]
    fn mpv_video_detection_identifies_video_files_and_excludes_images() {
        assert!(is_mpv_video_wallpaper(Path::new("clip.mp4")));
        assert!(is_mpv_video_wallpaper(Path::new("loop.WEBM")));
        assert!(!is_mpv_video_wallpaper(Path::new("photo.png")));
        assert!(!is_mpv_video_wallpaper(Path::new("scene.pkg")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_replaced_wallpaper_stays_until_the_new_one_has_come_into_view() {
        let mut sup = supervisor_mid_handoff(&["D1"]);
        let name = format!("Local\\fr-entrance-{}", std::process::id());
        sup.retiring[0].ready_event = OwnedNamedEvent::create(&name);
        sup.entrance = Duration::from_secs(30);
        sup.poll_retiring();
        assert!(sup.retiring[0].painted_at.is_none());

        frame_desktop_host::signal_named_event(&name);
        sup.poll_retiring();
        assert!(sup.retiring[0].painted_at.is_some(), "the wait begins");
        sup.entrance = Duration::ZERO;
        sup.poll_retiring();
        assert!(sup.retiring.is_empty());
        sup.stop();
    }

    #[test]
    fn stale_retiring_cleanup_is_scoped_to_the_display() {
        let mut sup = supervisor_mid_handoff(&["D1", "D2"]);
        sup.terminate_retiring_children("D2");
        assert_eq!(retiring_keys(&sup), ["D1"]);
        sup.terminate_retiring_children("default");
        assert!(sup.retiring.is_empty());
    }

    /// Supervisor showing `/a` on all displays, whose workers are `true` processes.
    #[cfg(target_os = "linux")]
    fn supervisor_on_all_displays() -> (WallpaperSupervisor, AppSettings) {
        let mut sup = WallpaperSupervisor::new();
        sup.worker_exe = PathBuf::from("/usr/bin/true");
        let settings = AppSettings::default();
        sup.apply_with_monitors("default", "/a".into(), None, &settings, &three())
            .expect("apply all");
        (sup, settings)
    }

    #[cfg(target_os = "linux")]
    fn three() -> BTreeSet<String> {
        ["D1", "D2", "D3"].map(String::from).into()
    }

    #[cfg(target_os = "linux")]
    fn shown(sup: &WallpaperSupervisor) -> Vec<(&str, &str)> {
        sup.workers
            .iter()
            .map(|(k, s)| (k.as_str(), s.wallpaper_path.to_str().expect("utf8")))
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn audible(sup: &WallpaperSupervisor, path: &str) -> usize {
        sup.workers
            .values()
            .filter(|s| s.audio != WorkerAudio::Duplicate && s.wallpaper_path == Path::new(path))
            .count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn assigning_one_display_keeps_the_others_showing_what_they_had() {
        let (mut sup, settings) = supervisor_on_all_displays();
        // `true` has exited by now; the worker being replaced has to stay alive.
        sup.workers.get_mut("default").expect("slot").child = Some(idle_child());
        let old = sup.workers["default"].child.as_ref().map(Child::id);
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply one");
        assert_eq!(shown(&sup), [("D1", "/a"), ("D2", "/b"), ("D3", "/a")]);
        assert_eq!(audible(&sup, "/a"), 1);
        // The all-displays worker stays until every replacement is ready.
        sup.poll_retiring();
        assert_eq!(retiring_keys(&sup), ["default"]);
        assert_eq!(Some(sup.retiring[0].child.id()), old);
        let waited: Vec<&str> = sup.retiring[0]
            .heirs
            .iter()
            .map(|(k, _)| k.as_str())
            .collect();
        assert_eq!(waited, ["D2", "D1", "D3"]);
        for (i, (_, event)) in sup.retiring[0].heirs.iter_mut().enumerate() {
            let name = format!("Local\\fr-test-heir-{}-{i}", std::process::id());
            *event = OwnedNamedEvent::create(&name);
        }
        for i in 0..3 {
            assert_eq!(retiring_keys(&sup), ["default"]);
            frame_desktop_host::signal_named_event(&format!(
                "Local\\fr-test-heir-{}-{i}",
                std::process::id()
            ));
            sup.poll_retiring();
        }
        assert!(sup.retiring.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn applying_again_during_a_split_keeps_the_all_displays_worker() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply D2");
        sup.apply_with_monitors("D3", "/c".into(), None, &settings, &three())
            .expect("apply D3");
        assert!(retiring_keys(&sup).contains(&"default"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_split_waits_for_the_newest_wallpaper_of_each_display() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.workers.get_mut("default").expect("slot").child = Some(idle_child());
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply D2");
        for key in ["D1", "D2", "D3"] {
            sup.workers.get_mut(key).expect("slot").child = Some(idle_child());
        }
        sup.apply_with_monitors("D2", "/c".into(), None, &settings, &three())
            .expect("apply D2 again");
        sup.workers.get_mut("D2").expect("slot").child = Some(idle_child());
        let name = |key: &str| format!("Local\\fr-test-newest-{}-{key}", std::process::id());
        for r in &mut sup.retiring {
            if r.heirs.is_empty() {
                r.ready_event = OwnedNamedEvent::create(&name("D2"));
            }
            for (key, event) in &mut r.heirs {
                // The first worker of D2 was displaced before it painted.
                let owner = if key == "D2" { "gone" } else { key.as_str() };
                *event = OwnedNamedEvent::create(&name(owner));
            }
        }
        for key in ["D2", "D1", "D3"] {
            assert!(retiring_keys(&sup).contains(&"default"));
            frame_desktop_host::signal_named_event(&name(key));
            sup.poll_retiring();
        }
        assert!(sup.retiring.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn one_display_given_the_same_wallpaper_adds_no_workers() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/a".into(), None, &settings, &three())
            .expect("apply one");
        assert_eq!(shown(&sup), [("default", "/a")]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_wallpaper_on_three_displays_has_sound_once_even_after_that_one_changes() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply D2");
        sup.apply_with_monitors("D1", "/c".into(), None, &settings, &three())
            .expect("apply D1");
        assert_eq!(shown(&sup), [("D1", "/c"), ("D2", "/b"), ("D3", "/a")]);
        assert_eq!(audible(&sup, "/a"), 1);
        assert_eq!(audible(&sup, "/b"), 1);
        sup.apply_with_monitors("default", "/a".into(), None, &settings, &three())
            .expect("apply all");
        assert_eq!(audible(&sup, "/a"), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn applying_on_one_display_while_paused_resumes_the_others() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply D2");
        sup.set_paused(true, &settings).expect("pause");
        sup.apply_with_monitors("D2", "/c".into(), None, &settings, &three())
            .expect("apply while paused");
        assert!(!sup.is_paused());
        assert_eq!(shown(&sup), [("D1", "/a"), ("D2", "/c"), ("D3", "/a")]);
        assert!(sup.workers.values().all(|slot| slot.child.is_some()));
        assert_eq!(audible(&sup, "/a"), 1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn stopping_one_wallpaper_leaves_the_other_displays_running() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply D2");
        assert_eq!(sup.stop_wallpaper("/b"), ["D2"]);
        assert_eq!(shown(&sup), [("D1", "/a"), ("D3", "/a")]);
        assert!(sup.stop_wallpaper("/b").is_empty());
        assert_eq!(sup.stop_wallpaper("/a"), ["D1", "D3"]);
        assert_eq!(sup.worker_keys(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn going_back_restores_per_display_wallpapers_after_trying_one_on_all() {
        let (mut sup, settings) = supervisor_on_all_displays();
        for (monitor, path) in [("D2", "/b"), ("D3", "/c")] {
            sup.apply_with_monitors(monitor, path.into(), None, &settings, &three())
                .expect("apply");
        }
        let before = sup.snapshot();
        sup.apply_with_monitors("default", "/t".into(), None, &settings, &three())
            .expect("try");
        sup.restore_with_monitors(&before, &settings, &three())
            .expect("go back");
        assert_eq!(shown(&sup), [("D1", "/a"), ("D2", "/b"), ("D3", "/c")]);
        assert_eq!(sup.snapshot(), before);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn going_back_from_one_display_restores_the_all_displays_worker() {
        let (mut sup, settings) = supervisor_on_all_displays();
        let before = sup.snapshot();
        sup.apply_with_monitors("D2", "/t".into(), None, &settings, &three())
            .expect("try");
        sup.restore_with_monitors(&before, &settings, &three())
            .expect("go back");
        assert_eq!(shown(&sup), [("default", "/a")]);
        assert!(sup.has_live(Path::new("/a")) && !sup.has_live(Path::new("/t")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn going_back_leaves_untouched_displays_running() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply");
        let pid = |s: &WallpaperSupervisor, k: &str| s.workers[k].child.as_ref().map(Child::id);
        let before = sup.snapshot();
        let kept = pid(&sup, "D3");
        sup.apply_with_monitors("D2", "/t".into(), None, &settings, &three())
            .expect("try");
        sup.restore_with_monitors(&before, &settings, &three())
            .expect("go back");
        assert_eq!(pid(&sup, "D3"), kept);
        assert_eq!(sup.snapshot(), before);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn going_back_restores_a_paused_state() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.set_paused(true, &settings).expect("pause");
        let before = sup.snapshot();
        assert!(before.paused);
        sup.apply_with_monitors("default", "/t".into(), None, &settings, &three())
            .expect("try");
        sup.restore_with_monitors(&before, &settings, &three())
            .expect("go back");
        assert!(sup.is_paused());
        assert!(sup.workers.values().all(|s| s.child.is_none()));
        assert_eq!(sup.snapshot(), before);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn going_back_restores_no_wallpaper() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.stop();
        let before = sup.snapshot();
        sup.apply_with_monitors("default", "/t".into(), None, &settings, &three())
            .expect("try");
        sup.restore_with_monitors(&before, &settings, &three())
            .expect("go back");
        assert!(sup.workers.is_empty() && sup.retiring.is_empty());
        assert_eq!(sup.worker_keys(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn reloading_one_wallpaper_restarts_only_its_workers_and_keeps_one_sound() {
        // Without a display no monitor is listed, so every saved key is applied as it is.
        if !connected_monitors().is_empty() {
            return;
        }
        let (mut sup, settings) = supervisor_on_all_displays();
        let pid =
            |sup: &WallpaperSupervisor, key: &str| sup.workers[key].child.as_ref().map(Child::id);
        let first = pid(&sup, "default");
        sup.reload_wallpaper("/a", &settings).expect("reload all");
        assert_eq!(shown(&sup), [("default", "/a")]);
        assert_ne!(pid(&sup, "default"), first);
        assert_eq!(audible(&sup, "/a"), 1);

        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("apply D2");
        let other = pid(&sup, "D2");
        for _ in 0..2 {
            sup.reload_wallpaper("/a", &settings).expect("reload /a");
            assert_eq!(shown(&sup), [("D1", "/a"), ("D2", "/b"), ("D3", "/a")]);
            assert_eq!(audible(&sup, "/a"), 1);
            assert_eq!(pid(&sup, "D2"), other);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_split_puts_the_all_displays_worker_back() {
        let (mut sup, settings) = supervisor_on_all_displays();
        sup.workers.get_mut("default").expect("slot").child = Some(idle_child());
        let old = sup.workers["default"].child.as_ref().map(Child::id);
        sup.worker_exe = PathBuf::from("/usr/bin/false");
        sup.apply_with_monitors("D2", "/b".into(), None, &settings, &three())
            .expect("spawn");
        for _ in 0..100 {
            thread::sleep(Duration::from_millis(10));
            sup.poll();
            if sup.workers.contains_key("default") {
                break;
            }
        }
        assert_eq!(shown(&sup), [("default", "/a")]);
        assert_eq!(sup.workers["default"].child.as_ref().map(Child::id), old);
        assert!(sup.retiring.is_empty());
    }
}
