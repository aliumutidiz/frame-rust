//! Updates in the background: looks for a new release regularly and, if the user asked for it,
//! installs one while nobody is using the computer.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[cfg(windows)]
use frame_desktop_host::{icons::input_idle_time, pause::fullscreen_app_open};

use super::UiApp;
use crate::ipc::UiToast;
use crate::updater::{
    UpdateCheckResult, UpdateDownloadProgress, check_for_updates, download_msi_with_progress,
    prepare_msi_upgrade,
};

/// Time between two looks at GitHub Releases.
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
/// Wait after a failed check, or before another try at an automatic installation.
const RETRY_DELAY: Duration = Duration::from_secs(30 * 60);
/// How long the computer must be unused before an update installs by itself.
#[cfg(any(windows, test))]
const INSTALL_IDLE_TIME: Duration = Duration::from_secs(10 * 60);
/// Time between two looks at whether the computer is unused; listing the windows has a cost.
#[cfg(windows)]
const UNUSED_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// The main loop runs at least every second; a longer gap means the computer slept.
#[cfg(any(windows, test))]
const SLEEP_GAP: Duration = Duration::from_secs(60);

/// How long the computer has been awake. Windows counts the time asleep as time without input,
/// so the idle time alone would look long enough at the moment the user comes back.
#[cfg(any(windows, test))]
struct AwakeClock {
    since: Instant,
    last_tick: Instant,
}

#[cfg(any(windows, test))]
impl AwakeClock {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            last_tick: now,
        }
    }

    fn tick(&mut self, now: Instant) {
        if now.duration_since(self.last_tick) > SLEEP_GAP {
            self.since = now;
        }
        self.last_tick = now;
    }

    fn unused_long_enough(&self, idle: Duration) -> bool {
        idle >= INSTALL_IDLE_TIME && self.last_tick.duration_since(self.since) >= INSTALL_IDLE_TIME
    }
}

pub(super) struct UpdateSchedule {
    next_check: Instant,
    #[cfg(windows)]
    next_install: Instant,
    #[cfg(windows)]
    awake: AwakeClock,
    /// Automatic downloads of the announced version that failed.
    #[cfg(windows)]
    failures: u32,
    /// The version the user was told about, so later checks do not repeat it.
    announced: Option<String>,
    /// The version being downloaded without the user having asked for it.
    automatic: Option<String>,
}

impl UpdateSchedule {
    pub(super) fn new() -> Self {
        let now = Instant::now();
        Self {
            next_check: now,
            #[cfg(windows)]
            next_install: now,
            #[cfg(windows)]
            awake: AwakeClock::new(now),
            #[cfg(windows)]
            failures: 0,
            announced: None,
            automatic: None,
        }
    }

    /// Whether the current download or installation was started without the user.
    pub(super) fn is_automatic(&self) -> bool {
        self.automatic.is_some()
    }

    /// The user asked for the update that is already on its way.
    pub(super) fn take_over(&mut self) {
        self.automatic = None;
    }
}

/// The version to install by itself, if there is one. A version is tried only once: after a
/// failed installation the old program starts again and would otherwise repeat it forever.
#[cfg(any(windows, test))]
fn version_to_install<'a>(
    update: &'a UpdateCheckResult,
    attempted: Option<&str>,
) -> Option<&'a str> {
    let version = update.latest_version.as_deref()?;
    (update.update_available && update.msi_url.is_some() && attempted != Some(version))
        .then_some(version)
}

/// Wait after the given number of failed automatic downloads: 30 minutes, doubling up to 16 hours,
/// so a release that cannot be verified is not downloaded all day.
#[cfg(any(windows, test))]
fn download_retry_delay(failures: u32) -> Duration {
    RETRY_DELAY * 2u32.pow(failures.saturating_sub(1).min(5))
}

/// Starts the program again after an update that could not begin.
pub(super) fn restart_program(program: Option<&Path>, minimized: bool) -> bool {
    let Some(program) = program else {
        return false;
    };
    let mut command = std::process::Command::new(program);
    if minimized {
        command.arg("--minimized");
    }
    command.spawn().is_ok()
}

impl UiApp {
    /// Call regularly: starts the check or the installation that is due.
    pub(super) fn tick_updates(&mut self) {
        #[cfg(windows)]
        self.updates.awake.tick(Instant::now());
        if self.config.max_seconds.is_some() || !self.settings.check_for_updates {
            return;
        }
        if Instant::now() >= self.updates.next_check {
            self.start_update_check();
        }
        #[cfg(windows)]
        self.tick_automatic_install();
    }

    /// A check the user asked for: its result is always reported.
    pub(super) fn check_updates_now(&mut self) {
        self.updates.announced = None;
        self.start_update_check();
    }

    fn start_update_check(&mut self) {
        self.updates.next_check = Instant::now() + CHECK_INTERVAL;
        let tx = self.update_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(check_for_updates());
        });
    }

    pub(super) fn receive_update_check(&mut self, update: UpdateCheckResult) {
        if let Some(ref err) = update.error {
            tracing::warn!("update check failed: {err}");
            self.updates.next_check = Instant::now() + RETRY_DELAY;
            // Being offline for a while does not take back the update already found.
            if self.updates.announced.is_some() {
                return;
            }
        }
        let mut toast = None;
        if update.update_available && update.latest_version != self.updates.announced {
            let version = update.latest_version.as_deref().unwrap_or("new");
            toast = Some(UiToast {
                kind: "info".into(),
                message: self.tr_ui_fmt(
                    "toast.updateAvailable",
                    "Update {version} is available",
                    &[("version", version)],
                ),
            });
            self.updates.announced.clone_from(&update.latest_version);
            #[cfg(windows)]
            {
                self.updates.failures = 0;
            }
        }
        self.latest_update = Some(update);
        if self.session.is_some() {
            self.push_state_to_ui(toast);
        }
    }

    /// Downloads and verifies the installer; [`Self::receive_installer`] gets the result.
    pub(super) fn start_update_download(&mut self, url: String, name: Option<String>) {
        self.update_download_in_flight = true;
        let tx = self.install_update_tx.clone();
        let progress_tx = self.update_progress_tx.clone();
        let update = self.latest_update.as_ref();
        let expected_size = update.and_then(|u| u.msi_size_bytes);
        let expected_sha256 = update.and_then(|u| u.msi_sha256.clone());
        let sha256sums_url = update.and_then(|u| u.sha256sums_url.clone());
        std::thread::spawn(move || {
            let result = download_msi_with_progress(
                &url,
                name.as_deref(),
                expected_size,
                expected_sha256.as_deref(),
                sha256sums_url.as_deref(),
                |progress| {
                    let _ = progress_tx.send(progress);
                },
            );
            let _ = tx.send(result);
        });
    }

    /// Ends the main loop to install the downloaded update, unless an automatic one has to wait.
    pub(super) fn receive_installer(&mut self, result: Result<PathBuf, String>) {
        self.update_download_in_flight = false;
        let prepared = result.and_then(|msi| self.prepare_install(msi));
        match prepared {
            Ok(Some((msi, helper))) => {
                tracing::info!(
                    msi = %msi.display(),
                    "update installer verified; shutting down frame-rust for clean upgrade"
                );
                self.pending_update = Some((msi, helper));
                self.running = false;
            }
            Ok(None) => {
                tracing::info!("computer in use again; update put off");
                self.end_automatic_update();
            }
            Err(err) if self.updates.is_automatic() => {
                tracing::warn!("automatic update failed: {err}");
                #[cfg(windows)]
                {
                    self.updates.failures += 1;
                    self.updates.next_install =
                        Instant::now() + download_retry_delay(self.updates.failures);
                }
                self.end_automatic_update();
            }
            Err(err) => {
                if let Some(ref session) = self.session {
                    session.push_update_progress(&UpdateDownloadProgress {
                        stage: "error".into(),
                        percent: 0,
                        downloaded_bytes: 0,
                        total_bytes: 0,
                        message: err.clone(),
                    });
                }
                self.push_state_to_ui(Some(UiToast {
                    kind: "error".into(),
                    message: err,
                }));
            }
        }
    }

    /// Does what can fail while the program still runs. Returns the installer and the program
    /// that will run it, or `None` if an automatic update has to wait.
    fn prepare_install(&mut self, msi: PathBuf) -> Result<Option<(PathBuf, PathBuf)>, String> {
        #[cfg(windows)]
        if self.updates.is_automatic() && !self.may_install_automatically() {
            let _ = std::fs::remove_file(&msi);
            return Ok(None);
        }
        let helper = prepare_msi_upgrade(&msi)?;
        #[cfg(windows)]
        if let Some(version) = self.updates.automatic.clone() {
            self.note_automatic_install(version)?;
        }
        Ok(Some((msi, helper)))
    }

    /// Forgets the automatic update, also its progress, which the window never showed.
    fn end_automatic_update(&mut self) {
        self.updates.automatic = None;
        while self.update_progress_rx.try_recv().is_ok() {}
    }

    #[cfg(windows)]
    fn tick_automatic_install(&mut self) {
        if !self.settings.auto_install_updates
            || self.update_download_in_flight
            || Instant::now() < self.updates.next_install
        {
            return;
        }
        let attempted = self.settings.auto_update_attempted.as_deref();
        let Some((version, url, name)) = self.latest_update.as_ref().and_then(|update| {
            let version = version_to_install(update, attempted)?.to_string();
            Some((version, update.msi_url.clone()?, update.msi_name.clone()))
        }) else {
            return;
        };
        if !self.may_install_automatically() || crate::updater::is_portable_install() {
            self.updates.next_install = Instant::now() + UNUSED_CHECK_INTERVAL;
            return;
        }
        tracing::info!(%version, "computer unused; downloading the update");
        self.updates.next_install = Instant::now() + RETRY_DELAY;
        self.updates.automatic = Some(version);
        self.start_update_download(url, name);
    }

    /// Whether the user wants automatic updates and closing the program now would go unnoticed.
    #[cfg(windows)]
    fn may_install_automatically(&self) -> bool {
        self.settings.check_for_updates
            && self.settings.auto_install_updates
            && self.session.is_none()
            && !self.trying()
            && !self.yt_task_active
            && self.active_external_downloads.is_empty()
            && self.updates.awake.unused_long_enough(input_idle_time())
            && !fullscreen_app_open()
            // A new worker cannot start on a display that is off, while a running one waits for it.
            && self.supervisor.displays_connected()
    }

    /// Saves what the next start has to know. Without the version a failing installer would run
    /// again and again.
    #[cfg(windows)]
    fn note_automatic_install(&mut self, version: String) -> Result<(), String> {
        let attempted = self.settings.auto_update_attempted.replace(version);
        self.settings.resume_paused = self.supervisor.is_paused();
        self.settings.save(&self.config_path).inspect_err(|_| {
            self.settings.auto_update_attempted = attempted;
            self.settings.resume_paused = false;
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::parse_github_release_json;

    #[test]
    fn an_update_installs_by_itself_only_once_and_only_with_an_installer() {
        let release = r#"{"tag_name":"v9.0.0","html_url":"","assets":[{"name":"a.msi","browser_download_url":"https://github.com/a.msi","size":1}]}"#;
        let update = parse_github_release_json(release, "3.2.0");
        assert_eq!(version_to_install(&update, None), Some("v9.0.0"));
        assert_eq!(version_to_install(&update, Some("v8.0.0")), Some("v9.0.0"));
        assert_eq!(version_to_install(&update, Some("v9.0.0")), None);

        let current = parse_github_release_json(release, "9.0.0");
        assert_eq!(version_to_install(&current, None), None);
        let no_installer = r#"{"tag_name":"v9.0.0","html_url":"","assets":[]}"#;
        let update = parse_github_release_json(no_installer, "3.2.0");
        assert_eq!(version_to_install(&update, None), None);
    }

    #[test]
    fn time_asleep_does_not_count_as_unused() {
        let start = Instant::now();
        let second = Duration::from_secs(1);
        let mut clock = AwakeClock::new(start);
        let mut now = start;
        for _ in 0..INSTALL_IDLE_TIME.as_secs() {
            now += second;
            clock.tick(now);
        }
        assert!(clock.unused_long_enough(INSTALL_IDLE_TIME));
        assert!(!clock.unused_long_enough(INSTALL_IDLE_TIME - second));

        // Hours asleep: Windows reports them as idle.
        now += Duration::from_secs(8 * 60 * 60);
        clock.tick(now);
        assert!(!clock.unused_long_enough(Duration::from_secs(8 * 60 * 60)));
        for _ in 0..INSTALL_IDLE_TIME.as_secs() {
            now += second;
            clock.tick(now);
        }
        assert!(clock.unused_long_enough(INSTALL_IDLE_TIME));
    }

    #[test]
    fn failed_automatic_downloads_wait_longer_each_time() {
        assert_eq!(download_retry_delay(1), RETRY_DELAY);
        assert_eq!(download_retry_delay(2), RETRY_DELAY * 2);
        assert_eq!(download_retry_delay(6), RETRY_DELAY * 32);
        assert_eq!(download_retry_delay(100), RETRY_DELAY * 32);
    }
}
