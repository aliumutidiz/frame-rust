//! "Try on desktop": plays a wallpaper with the supervisor's workers without saving it, and goes
//! back after [`TRY_TIME`] unless the user keeps it. Discover items are first downloaded into the
//! trial folder. The countdown runs on the app's main loop, so it needs no window.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use super::UiApp;
use crate::catalog::{catalog_install_root, install_catalog_wallpaper_into, list_free_catalog};
use crate::ipc::{UiToast, UiTrial};
use crate::sources::{
    ExternalDownloadProgress, ExternalWallpaperItem, download_external_wallpaper_into,
    external_downloads_dir,
};
use crate::supervisor::connected_monitors;
use crate::trial::{
    Snapshot, Start, TRY_TIME, clear_root, move_into_library, plan_start, prepare_root,
    remove_in_root, seconds_left, shows, trial_root,
};

/// How often to look for a monitor that was plugged in or out.
const MONITOR_CHECK: Duration = Duration::from_secs(2);

/// A downloaded wallpaper that is being tried.
struct Download {
    /// Its own folder under the trial folder.
    dir: PathBuf,
    /// Where **Keep** moves it.
    library: PathBuf,
}

enum Phase {
    Downloading {
        cancel: Arc<AtomicBool>,
    },
    Playing {
        path: PathBuf,
        download: Option<Download>,
        snapshot: Snapshot,
        connected: BTreeSet<String>,
        started: Instant,
        deadline: Instant,
        checked: Instant,
    },
}

struct Trial {
    id: u64,
    /// The library path or the Discover item's ID, to recognise a second click.
    what: String,
    title: String,
    /// Monitor key, `"default"` for all displays.
    target: String,
    phase: Phase,
}

/// The one wallpaper being tried, and the downloads on their way.
pub(super) struct TrialState {
    current: Option<Trial>,
    last_id: u64,
    root: PathBuf,
    done_tx: Sender<(u64, Result<PathBuf, String>)>,
    done_rx: Receiver<(u64, Result<PathBuf, String>)>,
    progress_tx: Sender<(u64, ExternalDownloadProgress)>,
    progress_rx: Receiver<(u64, ExternalDownloadProgress)>,
    /// Trial folders to delete once no worker reads them.
    doomed: Vec<PathBuf>,
}

impl Default for TrialState {
    fn default() -> Self {
        let (done_tx, done_rx) = mpsc::channel();
        let (progress_tx, progress_rx) = mpsc::channel();
        Self {
            current: None,
            last_id: 0,
            root: trial_root(),
            done_tx,
            done_rx,
            progress_tx,
            progress_rx,
            doomed: Vec::new(),
        }
    }
}

impl TrialState {
    /// A new trial's ID and its folder name under the trial folder.
    fn next(&mut self) -> (u64, PathBuf) {
        self.last_id += 1;
        let dir = self
            .root
            .join(format!("{}-{}", std::process::id(), self.last_id));
        (self.last_id, dir)
    }

    /// Deletes what a crash left in the trial folder.
    pub(super) fn clear_leftovers(&self) {
        clear_root(&self.root);
    }
}

impl UiApp {
    /// A wallpaper is being downloaded to be tried, or is being tried.
    pub(super) fn trying(&self) -> bool {
        self.trial.current.is_some()
    }

    /// A tried wallpaper is on the desktop.
    pub(super) fn trial_playing(&self) -> bool {
        matches!(
            self.trial.current,
            Some(Trial {
                phase: Phase::Playing { .. },
                ..
            })
        )
    }

    /// The download being waited for, so the main loop looks often.
    pub(super) fn trial_downloading(&self) -> bool {
        matches!(
            self.trial.current,
            Some(Trial {
                phase: Phase::Downloading { .. },
                ..
            })
        )
    }

    fn error_toast(&mut self, key: &str, fallback: &str, args: &[(&str, &str)]) {
        let message = self.tr_ui_fmt(key, fallback, args);
        tracing::warn!("{message}");
        self.push_state_to_ui(Some(UiToast {
            kind: "error".into(),
            message,
        }));
    }

    fn try_failed_toast(&mut self, title: &str, error: &str) {
        self.error_toast(
            "toast.tryFailed",
            "Could not try {title}: {error}",
            &[("title", title), ("error", error)],
        );
    }

    fn info_toast(&mut self, key: &str, fallback: &str, title: &str) {
        let message = self.tr_ui_fmt(key, fallback, &[("title", title)]);
        self.push_state_to_ui(Some(UiToast {
            kind: "info".into(),
            message,
        }));
    }

    pub(super) fn try_wallpaper(
        &mut self,
        path: &str,
        title: Option<String>,
        monitor_key: Option<String>,
    ) {
        let target = monitor_key
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.settings.resolved_default_monitor().to_string());
        let wallpaper = PathBuf::from(path);
        let title = title
            .or_else(|| self.find_title_for_path(&wallpaper))
            .unwrap_or_else(|| self.tr_ui("common.wallpaper", "Wallpaper"));
        if !wallpaper.exists() {
            self.try_failed_toast(&title, &format!("`{path}` is missing"));
            return;
        }
        let (id, _) = self.trial.next();
        self.start_playing(id, path.to_string(), title, target, wallpaper, None);
    }

    /// The path of the library wallpaper with the ID `id`, unless it is missing.
    fn library_path(&self, id: &str) -> Option<(String, String)> {
        self.library
            .iter()
            .find(|w| w.id == id)
            .map(|w| (w.path.clone(), w.title.clone()))
    }

    pub(super) fn try_catalog(&mut self, id: &str) {
        if let Some((path, title)) = self.library_path(id) {
            self.try_wallpaper(&path, Some(title), Some("default".into()));
            return;
        }
        let (trial_id, dir) = self.trial.next();
        let installed = prepare_root(&self.trial.root)
            .map_err(|e| e.to_string())
            .and_then(|()| install_catalog_wallpaper_into(&dir, id));
        match installed {
            Ok((path, title)) => {
                let download = Download {
                    dir,
                    library: catalog_install_root(),
                };
                self.start_playing(
                    trial_id,
                    id.to_string(),
                    title,
                    "default".into(),
                    path,
                    Some(download),
                );
            }
            Err(err) => {
                self.trial.doomed.push(dir);
                let title = list_free_catalog(&BTreeSet::new())
                    .into_iter()
                    .find(|c| c.id == id)
                    .map_or_else(|| id.to_string(), |c| c.title);
                self.try_failed_toast(&title, &err);
            }
        }
    }

    pub(super) fn try_external(&mut self, item: ExternalWallpaperItem) {
        // Wallsflow gives apps only a short preview.
        if item.source == "wallsflow" {
            return;
        }
        if let Some((path, title)) = self.library_path(&item.id) {
            self.try_wallpaper(&path, Some(title), None);
            return;
        }
        let target = self.settings.resolved_default_monitor().to_string();
        let current = self.trial.current.as_ref();
        if current.is_some_and(|t| t.what == item.id && t.target == target) {
            return;
        }
        self.end_trial();
        let (id, dir) = self.trial.next();
        let cancel = Arc::new(AtomicBool::new(false));
        self.trial.current = Some(Trial {
            id,
            what: item.id.clone(),
            title: item.title.clone(),
            target,
            phase: Phase::Downloading {
                cancel: Arc::clone(&cancel),
            },
        });
        let root = self.trial.root.clone();
        let done = self.trial.done_tx.clone();
        let progress = self.trial.progress_tx.clone();
        std::thread::spawn(move || {
            let result = prepare_root(&root)
                .map_err(|e| e.to_string())
                .and_then(|()| {
                    download_external_wallpaper_into(&dir, &item, &cancel, |p| {
                        let _ = progress.send((id, p));
                    })
                });
            if (result.is_err() || cancel.load(Ordering::Acquire))
                && let Err(e) = remove_in_root(&root, &dir)
            {
                tracing::warn!("could not delete {}: {e}", dir.display());
            }
            let _ = done.send((id, result));
            #[cfg(target_os = "linux")]
            crate::window::wake_main_loop();
        });
        self.push_trial();
    }

    /// Plays `path` on `target` without saving it, replacing whatever is being tried. A download
    /// keeps its `id`, so that a **Cancel** clicked just as it finished still counts.
    fn start_playing(
        &mut self,
        id: u64,
        what: String,
        title: String,
        target: String,
        path: PathBuf,
        download: Option<Download>,
    ) {
        let current = self
            .trial
            .current
            .as_ref()
            .map(|t| (t.what.as_str(), t.target.as_str()));
        let mut inherited = None;
        match plan_start(current, (&what, &target)) {
            Start::Ignore => {
                self.trial.doomed.extend(download.map(|d| d.dir));
                return;
            }
            Start::Replace => {
                if let Some(Trial {
                    phase:
                        Phase::Playing {
                            snapshot,
                            started,
                            download,
                            ..
                        },
                    ..
                }) = self.trial.current.take_if(|t| {
                    // A download is cancelled below like any other.
                    matches!(t.phase, Phase::Playing { .. })
                }) {
                    inherited = Some((snapshot, started));
                    self.trial.doomed.extend(download.map(|d| d.dir));
                } else {
                    self.end_trial();
                }
            }
            Start::GoBackFirst => self.end_trial(),
            Start::Fresh => {}
        }
        let connected = connected_monitors();
        let now = Instant::now();
        let (snapshot, started) = match inherited {
            Some(inherited) => inherited,
            None => {
                let snapshot = self.supervisor.snapshot();
                if shows(&snapshot, &path, &target, &connected) {
                    self.trial.doomed.extend(download.map(|d| d.dir));
                    self.info_toast(
                        "toast.tryAlreadyPlaying",
                        "{title} is already on your desktop",
                        &title,
                    );
                    return;
                }
                (snapshot, now)
            }
        };
        // Applying to one display leaves the paused others without workers.
        if self.supervisor.is_paused()
            && target != "default"
            && let Err(e) = self.supervisor.set_paused(false, &self.settings)
        {
            tracing::warn!("could not resume the wallpapers: {e}");
        }
        // The static Windows desktop and lock screen pictures wait for Keep (#57).
        let mut settings = self.settings.clone();
        settings.sync_windows_wallpaper = false;
        settings.sync_windows_lockscreen = false;
        self.supervisor.set_hold_static_sync(true);
        let result =
            self.supervisor
                .apply_on_monitor(&target, path.clone(), Some(title.clone()), &settings);
        self.trial.current = Some(Trial {
            id,
            what,
            title,
            target,
            phase: Phase::Playing {
                path,
                download,
                snapshot,
                connected,
                started,
                deadline: now + TRY_TIME,
                checked: now,
            },
        });
        match result {
            Ok(()) => {
                self.sync_tray_tooltip();
                self.push_state_to_ui(None);
            }
            Err(err) => self.fail_trial(&err),
        }
    }

    /// Ends the trial: cancels the download, or goes back to what ran before.
    pub(super) fn end_trial(&mut self) {
        self.close_trial(true);
    }

    /// Ends the trial without going back, for a caller that replaces or stops everything.
    pub(super) fn drop_trial(&mut self) {
        self.close_trial(false);
    }

    /// Makes way for a wallpaper that is about to be applied to `target`.
    pub(super) fn yield_trial(&mut self, target: &str) {
        self.close_trial(target != "default");
    }

    /// Ends the trial if it, or what it goes back to, uses the wallpaper at `key`
    /// (a normalized path).
    pub(super) fn end_trial_using(&mut self, key: &str) {
        let same = |p: &Path| frame_scene::normalize_wallpaper_key(p) == key;
        if let Some(Trial {
            phase: Phase::Playing { path, snapshot, .. },
            ..
        }) = &self.trial.current
            && (same(path) || snapshot.slots.iter().any(|s| same(&s.path)))
        {
            self.end_trial();
        }
    }

    fn close_trial(&mut self, go_back: bool) {
        let Some(trial) = self.trial.current.take() else {
            return;
        };
        self.supervisor.set_hold_static_sync(false);
        match trial.phase {
            Phase::Downloading { cancel } => {
                cancel.store(true, Ordering::Release);
                if let Some(session) = &self.session {
                    session.push_external_download_done(&trial.what, false);
                }
            }
            Phase::Playing {
                download,
                snapshot,
                started,
                ..
            } => {
                if go_back {
                    // Time spent trying does not count towards the next playlist change.
                    let now = Instant::now();
                    for last in self.playlist_last_cycles.values_mut() {
                        *last = (*last + started.elapsed()).min(now);
                    }
                    let mut snapshot = snapshot;
                    snapshot.paused |= self.supervisor.is_paused();
                    if let Err(err) = self.supervisor.restore(&snapshot, &self.settings) {
                        self.error_toast(
                            "toast.tryRestoreFailed",
                            "Could not restore your wallpaper: {error}",
                            &[("error", &err)],
                        );
                    }
                    self.sync_tray_tooltip();
                }
                self.trial.doomed.extend(download.map(|d| d.dir));
            }
        }
        self.push_trial();
    }

    fn fail_trial(&mut self, error: &str) {
        let title = self.trial.current.as_ref().map(|t| t.title.clone());
        self.end_trial();
        self.try_failed_toast(&title.unwrap_or_default(), error);
    }

    pub(super) fn go_back(&mut self, id: u64) {
        if self.trial.current.as_ref().is_some_and(|t| t.id == id) {
            self.end_trial();
            self.push_state_to_ui(None);
        }
    }

    /// Saves the tried wallpaper as **Apply** does, moving a download into the library.
    pub(super) fn keep_trial(&mut self, id: u64) {
        let Some(Trial {
            id: current,
            title,
            target,
            phase: Phase::Playing { path, download, .. },
            ..
        }) = &self.trial.current
        else {
            return;
        };
        if *current != id {
            return;
        }
        let (title, target, mut path) = (title.clone(), target.clone(), path.clone());
        let downloaded = download.is_some();
        if let Some(download) = download {
            match move_into_library(&path, &download.library) {
                Ok(kept) => path = kept,
                Err(e) => {
                    // The trial goes on, so there is still time to make room and try again.
                    self.error_toast(
                        "toast.tryKeepFailed",
                        "Could not keep {title}: {error}",
                        &[("title", &title), ("error", &e.to_string())],
                    );
                    return;
                }
            }
        }
        if let Some(Trial {
            phase: Phase::Playing { download, .. },
            ..
        }) = self.trial.current.take()
        {
            self.trial.doomed.extend(download.map(|d| d.dir));
        }
        self.supervisor.set_hold_static_sync(false);
        self.restart_rotation(&target);
        self.assign_wallpaper(&target, path.clone());
        let saved = self.settings.save(&self.config_path);
        let applied = if downloaded {
            self.rescan_library();
            // The worker moves over to the wallpaper's place in the library.
            self.supervisor
                .apply_on_monitor(&target, path, Some(title.clone()), &self.settings)
        } else {
            self.supervisor.sync_active_static_wallpapers(
                &self.settings,
                self.settings.sync_windows_wallpaper,
                self.settings.sync_windows_lockscreen,
            );
            self.supervisor.set_paused(false, &self.settings)
        };
        self.sync_tray_tooltip();
        self.push_trial();
        match applied.and(saved) {
            Ok(()) => {
                let message =
                    self.tr_ui_fmt("toast.applied", "Applied {title}", &[("title", &title)]);
                self.push_state_to_ui(Some(UiToast {
                    kind: "ok".into(),
                    message,
                }));
            }
            Err(message) => self.push_state_to_ui(Some(UiToast {
                kind: "error".into(),
                message,
            })),
        }
    }

    /// The main loop's share: download results, the countdown, a failing worker and changed
    /// monitors.
    pub(super) fn tick_trial(&mut self) {
        self.follow_trial_download();
        self.delete_doomed();
        let Some(Trial {
            title,
            phase:
                Phase::Playing {
                    path,
                    connected,
                    deadline,
                    checked,
                    ..
                },
            ..
        }) = &mut self.trial.current
        else {
            return;
        };
        let now = Instant::now();
        if now >= *deadline {
            let title = title.clone();
            self.end_trial();
            self.info_toast(
                "toast.tryTimedOut",
                "Went back from {title}: no answer",
                &title,
            );
            return;
        }
        let look = checked.elapsed() >= MONITOR_CHECK;
        #[cfg(target_os = "linux")]
        let look = look || self.monitors_due.is_some();
        if look {
            *checked = now;
            if connected_monitors() != *connected {
                let title = title.clone();
                self.end_trial();
                self.info_toast(
                    "toast.tryDisplaysChanged",
                    "Went back from {title}: the displays changed",
                    &title,
                );
                return;
            }
        }
        if self.supervisor.is_paused() {
            return;
        }
        let path = path.clone();
        let changed = self.supervisor.poll();
        let error = self.supervisor.status(&self.settings).last_error;
        if !self.supervisor.has_live(&path) || (changed && error.is_some()) {
            let error = crate::trial::failure_reason(error).unwrap_or_else(|| {
                self.tr_ui("toast.tryNotStarted", "the wallpaper did not start")
            });
            self.fail_trial(&error);
        } else if changed {
            self.push_state_to_ui(None);
        }
    }

    fn follow_trial_download(&mut self) {
        while let Ok((id, progress)) = self.trial.progress_rx.try_recv() {
            if self.trial.current.as_ref().is_some_and(|t| t.id == id)
                && self.trial_downloading()
                && let Some(session) = &self.session
            {
                let mut progress = progress.clone();
                progress.message = crate::i18n::translate_backend_message(
                    &self.settings.language,
                    &progress.message,
                );
                session.push_external_download_progress(&progress);
            }
        }
        while let Ok((id, result)) = self.trial.done_rx.try_recv() {
            let dir = self.trial.root.join(format!("{}-{id}", std::process::id()));
            if !(self.trial_downloading()
                && self.trial.current.as_ref().is_some_and(|t| t.id == id))
            {
                self.trial.doomed.push(dir);
                continue;
            }
            let Some(trial) = self.trial.current.take() else {
                continue;
            };
            if let Some(session) = &self.session {
                session.push_external_download_done(&trial.what, false);
            }
            match result {
                Ok(path) => {
                    let download = Download {
                        dir,
                        library: external_downloads_dir(),
                    };
                    self.start_playing(
                        id,
                        trial.what,
                        trial.title,
                        trial.target,
                        path,
                        Some(download),
                    );
                    self.push_trial();
                }
                Err(err) => {
                    self.push_trial();
                    self.try_failed_toast(&trial.title, &err);
                }
            }
        }
    }

    /// Deletes finished trial folders, after the workers that read them are gone.
    pub(super) fn delete_doomed(&mut self) {
        if self.trial.doomed.is_empty() || self.supervisor.has_retiring() {
            return;
        }
        let root = self.trial.root.clone();
        self.trial.doomed.retain(|dir| {
            // Never made: nothing to check or delete.
            if !dir.exists() {
                return false;
            }
            // Windows keeps files that a stopping worker still has open; the next round or the
            // next start gets them.
            remove_in_root(&root, dir)
                .inspect_err(|e| tracing::debug!("could not delete {}: {e}", dir.display()))
                .is_err()
        });
    }

    /// Tells the page what is being tried, so it can show or hide the trial bar.
    pub(super) fn push_trial(&self) {
        let Some(session) = &self.session else {
            return;
        };
        let view = self.trial.current.as_ref().map(|t| {
            let (downloading, seconds_left) = match &t.phase {
                Phase::Downloading { .. } => (Some(t.what.clone()), 0),
                Phase::Playing { deadline, .. } => (None, seconds_left(*deadline, Instant::now())),
            };
            UiTrial {
                id: t.id,
                title: t.title.clone(),
                downloading,
                seconds_left,
            }
        });
        session.push_trial(view.as_ref());
    }
}
