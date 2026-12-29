//! First-run setup state of the GNOME Shell extension, read from `org.gnome.Shell.Extensions`
//! (`GetExtensionInfo`, `EnableExtension`, `UserExtensionsEnabled`) and the version of the
//! `io.github.frame_rust.Wallpaper1` service, plus the bookkeeping that keeps a wallpaper
//! assignment waiting for the extension and rolls back one that failed for another reason.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use frame_scene::MonitorWallpaperAssignment;
use serde::Serialize;
use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

const UUID: &str = "frame-rust@zamiul-rashid.github.io";
const SHELL: &str = "org.gnome.Shell";
const SHELL_PATH: &str = "/org/gnome/Shell";
const EXTENSIONS: &str = "org.gnome.Shell.Extensions";
const SERVICE: &str = "io.github.frame_rust.Wallpaper";
const SERVICE_PATH: &str = "/io/github/frame_rust/Wallpaper";
const SERVICE_INTERFACE: &str = "io.github.frame_rust.Wallpaper1";
const PROTOCOL_VERSION: u32 = 1;
/// `StateVersion` of the extension that belongs to this build (`STATE_VERSION` in `extension.js`).
const STATE_VERSION: u32 = 2;
const POLL: Duration = Duration::from_secs(2);
/// How long after an assignment change a worker failure still counts as that change's fault.
const ROLLBACK_WINDOW: Duration = Duration::from_secs(30);

/// What the user has to do before wallpapers can be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SetupState {
    /// Nothing; no notice is shown.
    Ready,
    /// Wallpapers work, but the running shell still has the extension of another frame-rust
    /// version (packages are upgraded without logging out), so windows and the lock screen do
    /// not pause them.
    Outdated,
    /// Enabled but not yet serving; no notice, and not ready for a wallpaper either.
    Starting,
    /// The extension files are not installed.
    NotInstalled,
    /// Installed, but the running shell has not loaded this version yet.
    NeedsRelogin,
    /// Loaded and switched off.
    Disabled,
    /// All user extensions are switched off.
    AllDisabled,
    /// The extension does not support this GNOME Shell version.
    Unsupported,
    /// The shell could not load the extension.
    Error,
}

impl SetupState {
    /// Whether the extension can show a wallpaper.
    #[must_use]
    pub(crate) const fn shows_wallpapers(self) -> bool {
        matches!(self, Self::Ready | Self::Outdated)
    }
}

/// State pushed to `window.__frameReceiveSetup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SetupNotice {
    pub(crate) state: SetupState,
    /// The last `EnableExtension` click did not succeed.
    pub(crate) enable_failed: bool,
}

/// What the shell and the file system report.
#[derive(Debug, Default)]
struct Probe {
    /// `Version` of the running extension service, if its name is owned.
    service_version: Option<u32>,
    /// The service answered with another `StateVersion`, or has none.
    other_state_version: bool,
    /// `state` of `GetExtensionInfo`; `None` when the shell does not know the extension.
    state: Option<u32>,
    /// `enabled` of `GetExtensionInfo`.
    enabled: Option<bool>,
    user_extensions_enabled: bool,
    installed: bool,
}

/// Catalog key and English text saying why a wallpaper could not be shown in `state`, and what
/// to do next; `None` when the extension is ready and so is not the reason.
#[must_use]
pub(crate) const fn failure_text(state: SetupState) -> Option<(&'static str, &'static str)> {
    Some(match state {
        SetupState::Ready | SetupState::Outdated => return None,
        SetupState::Starting => (
            "setup.failStarting",
            "The frame-rust GNOME extension is still starting. The wallpaper will show when it is ready.",
        ),
        SetupState::NotInstalled => (
            "setup.notInstalled",
            "Wallpapers need the frame-rust GNOME extension. Install the frame-rust package (or the extension files), then log out and back in.",
        ),
        SetupState::NeedsRelogin => (
            "setup.failNeedsRelogin",
            "GNOME has not loaded the frame-rust extension yet. Log out and back in.",
        ),
        SetupState::Disabled => (
            "setup.failDisabled",
            "The frame-rust GNOME extension is turned off. Press Enable in the notice.",
        ),
        SetupState::AllDisabled => (
            "setup.allDisabled",
            "All GNOME extensions are switched off. Turn them on in the Extensions app to show wallpapers.",
        ),
        SetupState::Unsupported => (
            "setup.failUnsupported",
            "The frame-rust GNOME extension does not support this GNOME version. Look for a newer frame-rust release.",
        ),
        SetupState::Error => (
            "setup.error",
            "GNOME could not load the frame-rust extension. Check the Extensions app for details.",
        ),
    })
}

fn classify(probe: &Probe) -> SetupState {
    match probe.service_version {
        Some(PROTOCOL_VERSION) if probe.other_state_version => return SetupState::Outdated,
        Some(PROTOCOL_VERSION) => return SetupState::Ready,
        Some(_) => return SetupState::NeedsRelogin,
        None => {}
    }
    // `ExtensionState`: 2 inactive, 3 error, 4 out of date, 6 initialized, 99 uninstalled.
    match probe.state {
        None | Some(99) if probe.installed => SetupState::NeedsRelogin,
        None | Some(99) => SetupState::NotInstalled,
        Some(4) => SetupState::Unsupported,
        Some(_) if !probe.user_extensions_enabled => SetupState::AllDisabled,
        Some(3) => SetupState::Error,
        Some(state) if probe.enabled == Some(false) || matches!(state, 2 | 6) => {
            SetupState::Disabled
        }
        Some(_) => SetupState::Starting,
    }
}

fn extension_installed() -> bool {
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    frame_scene::linux_paths::data_home()
        .into_iter()
        .chain(std::env::split_paths(&data_dirs).filter(|p: &PathBuf| p.is_absolute()))
        .any(|dir| {
            dir.join("gnome-shell/extensions")
                .join(UUID)
                .join("metadata.json")
                .is_file()
        })
}

fn property(
    connection: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    name: &str,
) -> zbus::Result<OwnedValue> {
    let reply = connection.call_method(
        Some(destination),
        path,
        Some("org.freedesktop.DBus.Properties"),
        "Get",
        &(interface, name),
    )?;
    reply.body().deserialize()
}

/// Reads the current state; `None` when there is no GNOME Shell to ask.
fn probe(connection: &Connection) -> Option<SetupState> {
    let info: HashMap<String, OwnedValue> = connection
        .call_method(
            Some(SHELL),
            SHELL_PATH,
            Some(EXTENSIONS),
            "GetExtensionInfo",
            &(UUID,),
        )
        .and_then(|reply| reply.body().deserialize())
        .ok()?;
    let service_version = property(
        connection,
        SERVICE,
        SERVICE_PATH,
        SERVICE_INTERFACE,
        "Version",
    )
    .ok()
    .and_then(|v| u32::try_from(v).ok());
    let other_state_version = match property(
        connection,
        SERVICE,
        SERVICE_PATH,
        SERVICE_INTERFACE,
        "StateVersion",
    ) {
        Ok(version) => u32::try_from(version).ok() != Some(STATE_VERSION),
        // The first extension has no such property. A shell too busy to answer says nothing.
        Err(error) => matches!(error, zbus::Error::MethodError(..)),
    };
    Some(classify(&Probe {
        service_version,
        other_state_version,
        state: info
            .get("state")
            .and_then(|v| v.downcast_ref::<f64>().ok())
            .map(|v| v as u32),
        enabled: info
            .get("enabled")
            .and_then(|v| v.downcast_ref::<bool>().ok()),
        user_extensions_enabled: property(
            connection,
            SHELL,
            SHELL_PATH,
            EXTENSIONS,
            "UserExtensionsEnabled",
        )
        .ok()
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(true),
        installed: extension_installed(),
    }))
}

fn enable(connection: &Connection) -> bool {
    connection
        .call_method(
            Some(SHELL),
            SHELL_PATH,
            Some(EXTENSIONS),
            "EnableExtension",
            &(UUID,),
        )
        .and_then(|reply| reply.body().deserialize::<bool>())
        .unwrap_or_else(|err| {
            tracing::warn!("EnableExtension failed: {err}");
            false
        })
}

#[derive(Debug)]
struct Shared {
    notice: SetupNotice,
    changed: bool,
}

fn publish(shared: &Mutex<Shared>, notice: SetupNotice) {
    let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
    if shared.notice != notice {
        tracing::info!(state = ?notice.state, "GNOME extension setup state changed");
        shared.notice = notice;
        shared.changed = true;
        drop(shared);
        crate::window::wake_main_loop();
    }
}

fn watch(shared: &Mutex<Shared>, enable_rx: &Receiver<()>) {
    let connection = zbus::blocking::connection::Builder::session()
        .and_then(|b| b.method_timeout(Duration::from_secs(3)).build())
        .map_err(|err| tracing::warn!("setup check unavailable: {err}"))
        .ok();
    // With nothing to ask there is nothing to tell the user.
    let mut state = SetupState::Ready;
    let mut enable_failed = false;
    loop {
        if let Some(connection) = &connection {
            state = probe(connection).unwrap_or(state);
        }
        enable_failed &= !state.shows_wallpapers();
        publish(
            shared,
            SetupNotice {
                state,
                enable_failed,
            },
        );
        match enable_rx.recv_timeout(POLL) {
            Ok(()) => {
                enable_failed = !connection.as_ref().is_some_and(enable);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// Polls the setup state on a background thread and wakes the UI loop when it changes.
pub(crate) struct SetupWatcher {
    shared: Arc<Mutex<Shared>>,
    enable: Sender<()>,
}

impl SetupWatcher {
    /// Starts watching on GNOME; `None` elsewhere (layer-shell desktops need no extension).
    pub(crate) fn start() -> Option<Self> {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        if !desktop.split(':').any(|d| d.eq_ignore_ascii_case("gnome")) {
            return None;
        }
        // Every D-Bus call happens on the watcher thread, so a stuck shell never delays startup.
        let shared = Arc::new(Mutex::new(Shared {
            notice: SetupNotice {
                state: SetupState::Starting,
                enable_failed: false,
            },
            changed: false,
        }));
        let (enable_tx, enable_rx) = mpsc::channel::<()>();
        let worker = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("frame-setup".into())
            .spawn(move || watch(&worker, &enable_rx))
            .ok()?;
        Some(Self {
            shared,
            enable: enable_tx,
        })
    }

    pub(crate) fn notice(&self) -> SetupNotice {
        self.shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .notice
    }

    /// Returns the notice once after each change.
    pub(crate) fn take_change(&self) -> Option<SetupNotice> {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut shared.changed).then_some(shared.notice)
    }

    /// Asks the shell to enable the extension; only for an explicit user click.
    pub(crate) fn request_enable(&self) {
        let _ = self.enable.send(());
    }
}

type Assignments = BTreeMap<String, MonitorWallpaperAssignment>;

/// Remembers the assignments from before the latest change.
#[derive(Debug, Default)]
pub(crate) struct AssignmentHistory {
    current: Assignments,
    previous: Assignments,
    changed_at: Option<Instant>,
    /// A wallpaper failed because the extension was not ready; apply it once it is.
    pub(crate) waiting: bool,
}

impl AssignmentHistory {
    pub(crate) fn new(current: Assignments) -> Self {
        Self {
            current,
            ..Self::default()
        }
    }

    /// Records `now` if it differs from what was last seen.
    pub(crate) fn observe(&mut self, now: &Assignments) {
        if *now != self.current {
            self.previous = std::mem::replace(&mut self.current, now.clone());
            self.changed_at = Some(Instant::now());
        }
    }

    /// Returns `true` shortly after a change, when a failure is that change's.
    pub(crate) fn recently_changed(&self) -> bool {
        self.changed_at
            .is_some_and(|at| at.elapsed() < ROLLBACK_WINDOW)
    }

    /// The assignments to restore after a failed change.
    pub(crate) fn roll_back(&mut self) -> Assignments {
        self.changed_at = None;
        self.current = self.previous.clone();
        self.current.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_every_setup_step() {
        let probe = |state, enabled, user, installed| {
            classify(&Probe {
                service_version: None,
                other_state_version: false,
                state,
                enabled,
                user_extensions_enabled: user,
                installed,
            })
        };
        assert_eq!(probe(None, None, true, false), SetupState::NotInstalled);
        assert_eq!(probe(None, None, true, true), SetupState::NeedsRelogin);
        assert_eq!(
            probe(Some(2), Some(false), true, true),
            SetupState::Disabled
        );
        assert_eq!(probe(Some(6), None, true, true), SetupState::Disabled);
        assert_eq!(
            probe(Some(2), Some(false), false, true),
            SetupState::AllDisabled
        );
        assert_eq!(
            probe(Some(4), Some(true), false, true),
            SetupState::Unsupported
        );
        assert_eq!(probe(Some(3), Some(true), true, true), SetupState::Error);
        assert_eq!(probe(Some(8), Some(true), true, true), SetupState::Starting);
        let running = |version| {
            classify(&Probe {
                service_version: Some(version),
                ..Probe::default()
            })
        };
        assert_eq!(running(1), SetupState::Ready);
        assert_eq!(running(0), SetupState::NeedsRelogin);
    }

    #[test]
    fn an_extension_of_another_version_shows_wallpapers_and_asks_for_a_new_login() {
        let state = classify(&Probe {
            service_version: Some(PROTOCOL_VERSION),
            other_state_version: true,
            ..Probe::default()
        });
        assert_eq!(state, SetupState::Outdated);
        assert!(state.shows_wallpapers());
        assert_eq!(failure_text(state), None);
        for language in ["tr", "zh-CN", "fa", "fr", "vi"] {
            assert!(crate::i18n::tr(language, "setup.outdated").is_some());
        }
        assert!(include_str!("../../assets/app.js").contains("outdated: [\"setup.outdated\""));
        let extension = include_str!(
            "../../../../linux/gnome-shell-extension/frame-rust@zamiul-rashid.github.io/extension.js"
        );
        assert!(extension.contains(&format!("const STATE_VERSION = {STATE_VERSION};")));
        assert!(extension.contains(&format!("const PROTOCOL_VERSION = {PROTOCOL_VERSION};")));
    }

    #[test]
    fn every_state_but_ready_explains_a_failed_wallpaper() {
        use SetupState::*;
        assert_eq!(failure_text(Ready), None);
        for state in [
            Starting,
            NotInstalled,
            NeedsRelogin,
            Disabled,
            AllDisabled,
            Unsupported,
            Error,
        ] {
            let (key, english) = failure_text(state).unwrap();
            for language in ["tr", "zh-CN", "fa", "fr", "vi"] {
                let text = crate::i18n::tr(language, key);
                assert!(text.is_some_and(|t| t != english), "{language} {key}");
            }
        }
    }

    #[test]
    fn a_failed_change_rolls_back_once() {
        let of = |name: &str| {
            Assignments::from([(
                "default".to_string(),
                MonitorWallpaperAssignment {
                    wallpaper_path: PathBuf::from(name),
                    ..Default::default()
                },
            )])
        };
        let mut history = AssignmentHistory::new(of("a"));
        history.observe(&of("a"));
        assert!(!history.recently_changed());
        history.observe(&of("b"));
        assert!(history.recently_changed());
        assert_eq!(history.roll_back(), of("a"));
        assert!(!history.recently_changed());
        history.observe(&of("a"));
        assert!(!history.recently_changed());
    }
}
