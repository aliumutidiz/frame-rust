//! Global shortcuts through the `org.freedesktop.portal.GlobalShortcuts` portal (GNOME 48+).
//! The desktop asks the user to confirm the bindings; the preferred triggers are
//! `Ctrl+Alt+P`, `Ctrl+Alt+M` and `Ctrl+Alt+N` as on Windows. GNOME stores a yes; the app stores
//! a no ([`GlobalHotkeys::take_refusal`]). Without the portal shortcuts are unavailable and
//! startup is not affected.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST: &str = "org.freedesktop.portal.Request";
const PORTAL_SESSION: &str = "org.freedesktop.portal.Session";
const SESSION_TOKEN: &str = "frame_rust";

static LOGGED_UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// Action triggered by a global shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    /// `Ctrl+Alt+P`: Pause / Resume active wallpaper.
    TogglePause,
    /// `Ctrl+Alt+M`: Mute / Unmute global wallpaper audio.
    ToggleMute,
    /// `Ctrl+Alt+N`: Advance to next wallpaper in active playlist or library.
    NextWallpaper,
}

const BINDINGS: [(&str, &str, &str, HotkeyAction); 3] = [
    (
        "toggle-pause",
        "Pause or resume the wallpaper",
        "CTRL+ALT+p",
        HotkeyAction::TogglePause,
    ),
    (
        "toggle-mute",
        "Mute or unmute the wallpaper",
        "CTRL+ALT+m",
        HotkeyAction::ToggleMute,
    ),
    (
        "next-wallpaper",
        "Next wallpaper",
        "CTRL+ALT+n",
        HotkeyAction::NextWallpaper,
    ),
];

fn action_for(id: &str) -> Option<HotkeyAction> {
    BINDINGS.iter().find(|b| b.0 == id).map(|b| b.3)
}

/// The request object path the portal derives from our bus name and `handle_token`.
fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{PATH}/request/{sender}/{token}")
}

type Queue = Arc<Mutex<VecDeque<HotkeyAction>>>;

/// What [`GlobalHotkeys`] shares with its thread.
#[derive(Default)]
struct Session {
    connection: Option<Connection>,
    dropped: bool,
    refused: bool,
}

/// RAII portal shortcut session; dropping it closes the connection, which ends the session.
pub struct GlobalHotkeys {
    session: Arc<Mutex<Session>>,
    queue: Queue,
}

impl GlobalHotkeys {
    /// Binds the default shortcuts on a background thread, which does all talking to the portal
    /// so that a stuck one never delays the caller. Fails only if no thread can be started; a
    /// desktop without the portal is logged once.
    pub fn register_default(language: &str) -> Result<Self, String> {
        let language = language.to_string();
        let session = Arc::new(Mutex::new(Session::default()));
        let queue = Queue::default();
        let worker_session = Arc::clone(&session);
        let worker_queue = Arc::clone(&queue);
        std::thread::Builder::new()
            .name("frame-hotkeys".into())
            .spawn(move || {
                if let Err(err) = serve(&worker_session, &worker_queue, &language)
                    && !LOGGED_UNAVAILABLE.swap(true, Ordering::Relaxed)
                {
                    tracing::warn!("global shortcuts are unavailable on this desktop: {err}");
                }
            })
            .map_err(|e| format!("global shortcuts are unavailable: {e}"))?;
        Ok(Self { session, queue })
    }

    /// Drains the shortcut actions received since the last call.
    pub fn poll_actions(&mut self) -> Vec<HotkeyAction> {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Returns `true` once after the user has answered the desktop's question with Cancel.
    pub fn take_refusal(&mut self) -> bool {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut session.refused)
    }
}

impl Drop for GlobalHotkeys {
    fn drop(&mut self) {
        let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
        session.dropped = true;
        // Ends the listener thread's message stream and the portal session.
        if let Some(connection) = session.connection.take() {
            let _ = connection.close();
        }
    }
}

/// Connects, checks for the portal and runs the session until the connection closes.
fn serve(session: &Mutex<Session>, queue: &Queue, language: &str) -> zbus::Result<()> {
    let connection = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(3))
        .build()?;
    {
        let mut session = session.lock().unwrap_or_else(PoisonError::into_inner);
        if session.dropped {
            return Ok(());
        }
        session.connection = Some(connection.clone());
    }
    // Lets the portal attribute the session to our desktop file; absent on older portals.
    let options: HashMap<&str, Value<'_>> = HashMap::new();
    let _ = connection.call_method(
        Some(PORTAL),
        PATH,
        Some("org.freedesktop.host.portal.Registry"),
        "Register",
        &(crate::window::APP_ID, options),
    );
    // A plain call, which the method timeout covers; a caching proxy would not be.
    let result = connection
        .call_method(
            Some(PORTAL),
            PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(SHORTCUTS, "version"),
        )
        .and_then(|_| run_session(&connection, session, queue));
    let _ = session
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .connection
        .take();
    let _ = connection.close();
    result
}

fn signals(connection: &Connection) -> zbus::Result<MessageIterator> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(PORTAL)?
        .build();
    MessageIterator::for_match_rule(rule, connection, Some(64))
}

/// Waits for the `Response` signal of the request at `path` and returns its code (0 is success)
/// and results.
fn response(
    stream: &mut MessageIterator,
    path: &str,
    session: Option<&str>,
) -> zbus::Result<(u32, HashMap<String, OwnedValue>)> {
    for message in stream {
        let message = message?;
        let header = message.header();
        if header.interface().is_some_and(|i| i == PORTAL_SESSION)
            && header.member().is_some_and(|m| m == "Closed")
            && header.path().is_some_and(|p| Some(p.as_str()) == session)
        {
            return Err(zbus::Error::Failure(
                "portal session closed before response".into(),
            ));
        }
        if header.interface().is_some_and(|i| i == REQUEST)
            && header.member().is_some_and(|m| m == "Response")
            && header.path().is_some_and(|p| p.as_str() == path)
        {
            return message.body().deserialize();
        }
    }
    Err(zbus::Error::Failure("bus connection closed".into()))
}

fn run_session(
    connection: &Connection,
    shared: &Mutex<Session>,
    queue: &Queue,
) -> zbus::Result<()> {
    let unique = connection
        .unique_name()
        .map(|n| n.as_str().to_owned())
        .unwrap_or_default();
    let mut stream = signals(connection)?;

    let options = HashMap::from([
        ("handle_token", Value::from("frame_create")),
        ("session_handle_token", Value::from(SESSION_TOKEN)),
    ]);
    connection.call_method(
        Some(PORTAL),
        PATH,
        Some(SHORTCUTS),
        "CreateSession",
        &(options,),
    )?;
    let (code, created) = response(&mut stream, &request_path(&unique, "frame_create"), None)?;
    if code != 0 {
        return Err(zbus::Error::Failure(format!(
            "portal request refused ({code})"
        )));
    }
    let session = created
        .get("session_handle")
        .and_then(|v| v.downcast_ref::<&str>().ok())
        .ok_or_else(|| zbus::Error::Failure("no session handle".into()))?;
    let session = OwnedObjectPath::from(ObjectPath::try_from(session.to_owned())?);

    let shortcuts: Vec<(&str, HashMap<&str, Value<'_>>)> = BINDINGS
        .iter()
        .map(|&(id, description, trigger, _)| {
            let description = crate::i18n::translate_backend_message(language, description);
            let data = HashMap::from([
                ("description", Value::from(description.as_str())),
                ("preferred_trigger", Value::from(trigger)),
            ]);
            (id, data)
        })
        .collect();
    let bind = HashMap::from([("handle_token", Value::from("frame_bind"))]);
    connection.call_method(
        Some(PORTAL),
        PATH,
        Some(SHORTCUTS),
        "BindShortcuts",
        &(&session, shortcuts, "", bind),
    )?;
    // GNOME 50 answers Cancel with 2 ("ended in some other way"), not with 1 ("cancelled").
    let (code, _) = response(
        &mut stream,
        &request_path(&unique, "frame_bind"),
        Some(session.as_str()),
    )?;
    if code != 0 {
        tracing::info!("global shortcuts were declined ({code})");
        shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refused = true;
        crate::window::wake_main_loop();
        return Ok(());
    }

    for message in stream {
        let message = message?;
        let header = message.header();
        if header.interface().is_some_and(|i| i == PORTAL_SESSION)
            && header.member().is_some_and(|m| m == "Closed")
            && header
                .path()
                .is_some_and(|p| p.as_str() == session.as_str())
        {
            return Ok(());
        }
        if header.interface().is_none_or(|i| i != SHORTCUTS)
            || header.member().is_none_or(|m| m != "Activated")
        {
            continue;
        }
        let (handle, id, _time, _options): (
            OwnedObjectPath,
            String,
            u64,
            HashMap<String, OwnedValue>,
        ) = message.body().deserialize()?;
        if handle == session
            && let Some(action) = action_for(&id)
        {
            queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back(action);
            crate::window::wake_main_loop();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use zbus::blocking::connection::Builder;

    #[test]
    fn a_refusal_is_reported_once() {
        let mut hotkeys = GlobalHotkeys {
            session: Arc::default(),
            queue: Queue::default(),
        };
        assert!(!hotkeys.take_refusal());
        hotkeys.session.lock().unwrap().refused = true;
        assert!(hotkeys.take_refusal());
        assert!(!hotkeys.take_refusal());
    }

    struct PrivateBus(Child, String);

    impl PrivateBus {
        fn start() -> Self {
            let mut child = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--nopidfile", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .expect("private D-Bus daemon");
            let mut address = String::new();
            BufReader::new(child.stdout.take().expect("bus stdout"))
                .read_line(&mut address)
                .expect("bus address");
            Self(child, address.trim().to_owned())
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct MockShortcuts {
        refuse: bool,
    }

    const MOCK_SESSION: &str = "/org/freedesktop/portal/desktop/session/mock/frame_rust";

    #[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
    impl MockShortcuts {
        async fn create_session(
            &self,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] connection: &zbus::Connection,
        ) -> OwnedObjectPath {
            let token = <&str>::try_from(&options["handle_token"]).unwrap();
            let request = request_path(header.sender().unwrap().as_str(), token);
            let results = HashMap::from([("session_handle", Value::from(MOCK_SESSION))]);
            connection
                .emit_signal(
                    None::<&str>,
                    request.as_str(),
                    "org.freedesktop.portal.Request",
                    "Response",
                    &(0u32, results),
                )
                .await
                .unwrap();
            OwnedObjectPath::try_from(request).unwrap()
        }

        async fn bind_shortcuts(
            &self,
            session: OwnedObjectPath,
            shortcuts: Vec<(String, HashMap<String, OwnedValue>)>,
            _parent_window: String,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] connection: &zbus::Connection,
        ) -> OwnedObjectPath {
            assert_eq!(session.as_str(), MOCK_SESSION);
            assert_eq!(
                shortcuts
                    .iter()
                    .map(|(id, _)| id.as_str())
                    .collect::<Vec<_>>(),
                ["toggle-pause", "toggle-mute", "next-wallpaper"]
            );
            let token = <&str>::try_from(&options["handle_token"]).unwrap();
            let request = request_path(header.sender().unwrap().as_str(), token);
            let details = HashMap::<String, OwnedValue>::new();
            connection
                .emit_signal(
                    None::<&str>,
                    request.as_str(),
                    "org.freedesktop.portal.Request",
                    "Response",
                    &(u32::from(self.refuse), &details),
                )
                .await
                .unwrap();
            if !self.refuse {
                for id in ["toggle-pause", "unknown", "toggle-mute", "next-wallpaper"] {
                    connection
                        .emit_signal(
                            None::<&str>,
                            PATH,
                            SHORTCUTS,
                            "Activated",
                            &(&session, id, 0u64, &details),
                        )
                        .await
                        .unwrap();
                }
                connection
                    .emit_signal(
                        None::<&str>,
                        MOCK_SESSION,
                        "org.freedesktop.portal.Session",
                        "Closed",
                        &(&details,),
                    )
                    .await
                    .unwrap();
            }
            OwnedObjectPath::try_from(request).unwrap()
        }
    }

    fn exercise_portal(refuse: bool) -> (zbus::Result<()>, Vec<HotkeyAction>, bool) {
        let bus = PrivateBus::start();
        let _portal = Builder::address(bus.1.as_str())
            .unwrap()
            .name(PORTAL)
            .unwrap()
            .serve_at(PATH, MockShortcuts { refuse })
            .unwrap()
            .build()
            .unwrap();
        let client = Builder::address(bus.1.as_str()).unwrap().build().unwrap();
        let queue = Queue::default();
        let shared = Arc::new(Mutex::new(Session::default()));
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn({
            let client = client.clone();
            let queue = Arc::clone(&queue);
            let shared = Arc::clone(&shared);
            move || tx.send(run_session(&client, &shared, &queue)).unwrap()
        });
        let result = rx.recv_timeout(Duration::from_secs(3));
        let _ = client.close();
        worker.join().unwrap();
        let actions = queue.lock().unwrap().drain(..).collect();
        let refused = shared.lock().unwrap().refused;
        (
            result.expect("shortcut session did not finish"),
            actions,
            refused,
        )
    }

    #[test]
    fn refused_bind_exits_without_actions() {
        let (result, actions, refused) = exercise_portal(true);
        result.unwrap();
        assert!(refused);
        assert!(actions.is_empty());
    }

    #[test]
    fn dispatches_known_shortcuts_and_exits_when_session_is_closed() {
        let (result, actions, refused) = exercise_portal(false);
        result.unwrap();
        assert!(!refused);
        assert_eq!(
            actions,
            [
                HotkeyAction::TogglePause,
                HotkeyAction::ToggleMute,
                HotkeyAction::NextWallpaper
            ]
        );
    }

    // The actual registration tests use a private bus and do not open desktop dialogs.
    #[test]
    fn maps_ids_and_derives_request_paths() {
        assert_eq!(action_for("toggle-mute"), Some(HotkeyAction::ToggleMute));
        assert_eq!(action_for("other"), None);
        assert_eq!(
            request_path(":1.42", "t"),
            "/org/freedesktop/portal/desktop/request/1_42/t"
        );
    }
}
