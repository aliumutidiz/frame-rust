//! System tray icon over `org.kde.StatusNotifierItem` and `com.canonical.dbusmenu` (zbus).
//!
//! The item registers with `org.kde.StatusNotifierWatcher` (on Ubuntu provided by the
//! AppIndicator extension) and registers again whenever the watcher restarts. Without a watcher
//! the object stays exported and no icon is visible until one appears.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use zbus::blocking::Connection;
use zbus::blocking::connection::Builder;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, Structure, Value};

use crate::{DesktopHostError, Result, TrayCommand, TrayLabels};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";

// Menu item ids, matching the Windows command ids; separators only need to be unique.
const CMD_OPEN_UI: i32 = 1000;
const CMD_TOGGLE_PAUSE: i32 = 1001;
const CMD_TOGGLE_MUTE: i32 = 1002;
const CMD_RELOAD: i32 = 1003;
const CMD_EXIT: i32 = 1004;
const CMD_NEXT_WALLPAPER: i32 = 1005;
const CMD_NEXT_PLAYLIST: i32 = 1006;
const SEPARATOR_TOP: i32 = 2000;
const SEPARATOR_BOTTOM: i32 = 2001;

type WakeHandler = Arc<dyn Fn() + Send + Sync>;
type Props = HashMap<String, Value<'static>>;
type Pixmap = (i32, i32, Vec<u8>);

static NEXT_ITEM: AtomicU32 = AtomicU32::new(1);
static WAKE: Mutex<Option<WakeHandler>> = Mutex::new(None);
static ACTIVATION_TOKEN: Mutex<Option<String>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sets the callback run (on a D-Bus thread) after a tray command was queued, so an event loop
/// sleeping elsewhere can wake up and call [`SystemTrayIcon::poll_commands`].
pub fn set_tray_wake_handler(handler: impl Fn() + Send + Sync + 'static) {
    *lock(&WAKE) = Some(Arc::new(handler));
}

/// Takes the XDG activation token the tray host supplied with the last click, if any.
#[must_use]
pub fn take_tray_activation_token() -> Option<String> {
    lock(&ACTIVATION_TOKEN).take()
}

struct State {
    has_ui: bool,
    paused: bool,
    muted: bool,
    has_playlists: bool,
    labels: TrayLabels,
    tooltip: String,
    revision: u32,
    queue: VecDeque<TrayCommand>,
}

type Shared = Arc<Mutex<State>>;

fn push(state: &Shared, command: TrayCommand) {
    lock(state).queue.push_back(command);
    let wake = lock(&WAKE).clone();
    if let Some(wake) = wake {
        wake();
    }
}

fn command_for_id(id: i32) -> Option<TrayCommand> {
    match id {
        CMD_OPEN_UI => Some(TrayCommand::OpenUi),
        CMD_NEXT_WALLPAPER => Some(TrayCommand::NextWallpaper),
        CMD_NEXT_PLAYLIST => Some(TrayCommand::NextPlaylist),
        CMD_TOGGLE_PAUSE => Some(TrayCommand::TogglePause),
        CMD_TOGGLE_MUTE => Some(TrayCommand::ToggleMute),
        CMD_RELOAD => Some(TrayCommand::Reload),
        CMD_EXIT => Some(TrayCommand::Exit),
        _ => None,
    }
}

/// Menu rows in display order as `(id, label, checked)`; a `None` label is a separator.
fn menu_rows(state: &State) -> Vec<(i32, Option<String>, Option<bool>)> {
    let labels = &state.labels;
    let mut rows = Vec::with_capacity(8);
    if state.has_ui {
        rows.push((CMD_OPEN_UI, Some(labels.open_ui.clone()), None));
        rows.push((SEPARATOR_TOP, None, None));
    }
    let pause = if state.paused {
        &labels.resume
    } else {
        &labels.pause
    };
    rows.push((CMD_TOGGLE_PAUSE, Some(pause.clone()), Some(state.paused)));
    let mute = if state.muted {
        &labels.unmute
    } else {
        &labels.mute
    };
    rows.push((CMD_TOGGLE_MUTE, Some(mute.clone()), Some(state.muted)));
    if state.has_ui {
        rows.push((
            CMD_NEXT_WALLPAPER,
            Some(labels.next_wallpaper.clone()),
            None,
        ));
        if state.has_playlists {
            rows.push((CMD_NEXT_PLAYLIST, Some(labels.next_playlist.clone()), None));
        }
    }
    rows.push((CMD_RELOAD, Some(labels.reload.clone()), None));
    rows.push((SEPARATOR_BOTTOM, None, None));
    rows.push((CMD_EXIT, Some(labels.exit.clone()), None));
    rows
}

fn row_props(label: Option<&str>, checked: Option<bool>) -> Props {
    let mut props = Props::new();
    match label {
        // A single `_` marks a mnemonic in dbusmenu labels, so literal ones are doubled.
        Some(label) => {
            props.insert("label".into(), Value::from(label.replace('_', "__")));
        }
        None => {
            props.insert("type".into(), Value::from("separator"));
        }
    }
    if let Some(checked) = checked {
        props.insert("toggle-type".into(), Value::from("checkmark"));
        props.insert("toggle-state".into(), Value::from(i32::from(checked)));
    }
    props
}

fn item_props(state: &State, id: i32) -> Props {
    if id == 0 {
        return Props::from([("children-display".into(), Value::from("submenu"))]);
    }
    menu_rows(state)
        .into_iter()
        .find(|row| row.0 == id)
        .map(|(_, label, checked)| row_props(label.as_deref(), checked))
        .unwrap_or_default()
}

/// Converts PNG bytes to the one `(width, height, ARGB32 big-endian)` pixmap SNI expects.
fn png_to_pixmap(bytes: &[u8]) -> Option<Pixmap> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let pixels = &buf[..info.buffer_size()];
    let argb: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => pixels
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[3], p[0], p[1], p[2]])
            .collect(),
        png::ColorType::Rgb => pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [255, p[0], p[1], p[2]])
            .collect(),
        _ => return None,
    };
    Some((
        i32::try_from(info.width).ok()?,
        i32::try_from(info.height).ok()?,
        argb,
    ))
}

struct Item {
    state: Shared,
    icon: Option<Pixmap>,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "frame-rust"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "frame-rust"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        if self.icon.is_some() {
            ""
        } else {
            "preferences-desktop-wallpaper"
        }
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.icon.iter().cloned().collect()
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        let tooltip = lock(&self.state).tooltip.clone();
        (String::new(), Vec::new(), tooltip, String::new())
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    fn activate(&self, _x: i32, _y: i32) {
        let has_ui = lock(&self.state).has_ui;
        push(
            &self.state,
            if has_ui {
                TrayCommand::OpenUi
            } else {
                TrayCommand::TogglePause
            },
        );
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {}

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    fn provide_xdg_activation_token(&self, token: String) {
        *lock(&ACTIVATION_TOKEN) = Some(token);
    }

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct Menu {
    state: Shared,
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, (i32, Props, Vec<Value<'static>>)) {
        let state = lock(&self.state);
        let children = if parent_id == 0 && recursion_depth != 0 {
            menu_rows(&state)
                .into_iter()
                .map(|(id, label, checked)| {
                    Value::from(Structure::from((
                        id,
                        row_props(label.as_deref(), checked),
                        Vec::<Value<'static>>::new(),
                    )))
                })
                .collect()
        } else {
            Vec::new()
        };
        (
            state.revision,
            (parent_id, item_props(&state, parent_id), children),
        )
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, Props)> {
        let state = lock(&self.state);
        let ids = if ids.is_empty() {
            menu_rows(&state).into_iter().map(|row| row.0).collect()
        } else {
            ids
        };
        ids.into_iter()
            .map(|id| (id, item_props(&state, id)))
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<Value<'static>> {
        item_props(&lock(&self.state), id)
            .remove(name)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no property {name} on {id}")))
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if event_id == "clicked"
            && let Some(command) = command_for_id(id)
        {
            push(&self.state, command);
        }
    }

    fn event_group(&self, events: Vec<(i32, String, Value<'_>, u32)>) -> Vec<i32> {
        for (id, event_id, data, timestamp) in events {
            self.event(id, &event_id, data, timestamp);
        }
        Vec::new()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

/// StatusNotifierItem tray icon; removed when dropped.
pub struct SystemTrayIcon {
    connection: Connection,
    state: Shared,
}

impl SystemTrayIcon {
    /// Registers a tray icon with `tooltip` (worker menu: pause, mute, reload, exit).
    pub fn new(tooltip: &str) -> Result<Self> {
        Self::new_internal(tooltip, false, None, TrayLabels::default())
    }

    /// Registers a tray icon for the manager app (`Open frame-rust` and `Next Wallpaper` items).
    pub fn new_with_ui(tooltip: &str) -> Result<Self> {
        Self::new_internal(tooltip, true, None, TrayLabels::default())
    }

    /// Like [`SystemTrayIcon::new_with_ui`] with the icon taken from PNG bytes.
    pub fn new_with_ui_and_icon(tooltip: &str, custom_icon_png: Option<&[u8]>) -> Result<Self> {
        Self::new_internal(tooltip, true, custom_icon_png, TrayLabels::default())
    }

    /// Like [`SystemTrayIcon::new_with_ui_and_icon`] with localized menu labels.
    pub fn new_with_ui_and_icon_and_labels(
        tooltip: &str,
        custom_icon_png: Option<&[u8]>,
        labels: TrayLabels,
    ) -> Result<Self> {
        Self::new_internal(tooltip, true, custom_icon_png, labels)
    }

    fn new_internal(
        tooltip: &str,
        has_ui: bool,
        custom_icon_png: Option<&[u8]>,
        labels: TrayLabels,
    ) -> Result<Self> {
        let state: Shared = Arc::new(Mutex::new(State {
            has_ui,
            paused: false,
            muted: false,
            has_playlists: false,
            labels,
            tooltip: tooltip.to_string(),
            revision: 1,
            queue: VecDeque::new(),
        }));
        let name = format!(
            "org.kde.StatusNotifierItem-{}-{}",
            std::process::id(),
            NEXT_ITEM.fetch_add(1, Ordering::Relaxed)
        );
        let connection =
            serve(&name, &state, custom_icon_png.and_then(png_to_pixmap)).map_err(|err| {
                tracing::warn!("system tray unavailable: {err}");
                DesktopHostError::Unsupported("system tray icon (no D-Bus session bus)")
            })?;
        watch_watcher(connection.clone(), name);
        Ok(Self { connection, state })
    }

    /// Replaces the menu labels (e.g. after switching UI language).
    pub fn set_labels(&mut self, labels: TrayLabels) {
        {
            let mut state = lock(&self.state);
            state.labels = labels;
            state.revision += 1;
        }
        self.emit_changes();
    }

    /// Whether the menu offers "Next Playlist".
    pub fn set_has_playlists(&self, has_playlists: bool) {
        {
            let mut state = lock(&self.state);
            if state.has_playlists == has_playlists {
                return;
            }
            state.has_playlists = has_playlists;
            state.revision += 1;
        }
        self.emit_changes();
    }

    /// Updates menu checkmarks and the tooltip text.
    pub fn update_status(&mut self, paused: bool, muted: bool, tooltip: &str) {
        {
            let mut state = lock(&self.state);
            if state.paused == paused && state.muted == muted && state.tooltip == tooltip {
                return;
            }
            state.paused = paused;
            state.muted = muted;
            state.tooltip = tooltip.to_string();
            state.revision += 1;
        }
        self.emit_changes();
    }

    /// Returns `true` while some panel shows `StatusNotifierItem` icons. Asked live, since the
    /// user can enable or disable the panel extension at any time.
    #[must_use]
    pub fn has_host(&self) -> bool {
        zbus::blocking::proxy::Builder::<zbus::blocking::Proxy>::new(&self.connection)
            .destination(WATCHER)
            .and_then(|b| b.path(WATCHER_PATH))
            .and_then(|b| b.interface(WATCHER))
            .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
            .and_then(|b| b.build())
            .and_then(|watcher| watcher.get_property::<bool>("IsStatusNotifierHostRegistered"))
            .unwrap_or(false)
    }

    /// Drains queued tray commands.
    pub fn poll_commands(&mut self) -> Vec<TrayCommand> {
        lock(&self.state).queue.drain(..).collect()
    }

    fn emit_changes(&self) {
        let revision = lock(&self.state).revision;
        let server = self.connection.object_server();
        let result = server
            .interface::<_, Menu>(MENU_PATH)
            .and_then(|menu| {
                zbus::block_on(Menu::layout_updated(menu.signal_emitter(), revision, 0))
            })
            .and_then(|()| server.interface::<_, Item>(ITEM_PATH))
            .and_then(|item| zbus::block_on(Item::new_tool_tip(item.signal_emitter())));
        if let Err(err) = result {
            tracing::debug!("tray update signal failed: {err}");
        }
    }
}

impl Drop for SystemTrayIcon {
    fn drop(&mut self) {
        // Exit can wake the main loop before zbus replies to Event or EventGroup.
        // zbus holds a read lock through the reply. Wait for in-flight menu calls
        // to finish so the shell doesn't get NoReply when we disconnect.
        if let Ok(menu) = self
            .connection
            .object_server()
            .interface::<_, Menu>(MENU_PATH)
        {
            drop(menu.get_mut());
        }
        // Closing the connection releases the bus name, which makes the watcher remove the icon,
        // and ends the watcher thread's signal stream.
        let _ = self.connection.clone().close();
    }
}

fn serve(name: &str, state: &Shared, icon: Option<Pixmap>) -> zbus::Result<Connection> {
    Builder::session()?
        .method_timeout(std::time::Duration::from_secs(2))
        .serve_at(
            ITEM_PATH,
            Item {
                state: Arc::clone(state),
                icon,
            },
        )?
        .serve_at(
            MENU_PATH,
            Menu {
                state: Arc::clone(state),
            },
        )?
        .name(name.to_string())?
        .build()
}

fn register(connection: &Connection, name: &str) {
    if let Err(err) = connection.call_method(
        Some(WATCHER),
        WATCHER_PATH,
        Some(WATCHER),
        "RegisterStatusNotifierItem",
        &name,
    ) {
        tracing::info!("no StatusNotifierWatcher yet, tray icon not shown: {err}");
    }
}

/// Registers now and again every time a new watcher takes the well-known name.
fn watch_watcher(connection: Connection, name: String) {
    let spawned = std::thread::Builder::new()
        .name("frame-tray-watcher".into())
        .spawn(move || {
            // Subscribe before the first registration so a restart in between is not missed.
            let changes = zbus::blocking::fdo::DBusProxy::new(&connection)
                .and_then(|proxy| proxy.receive_name_owner_changed_with_args(&[(0, WATCHER)]));
            register(&connection, &name);
            let Ok(changes) = changes else {
                return;
            };
            for change in changes {
                if change.args().is_ok_and(|args| args.new_owner().is_some()) {
                    register(&connection, &name);
                }
            }
        });
    if let Err(err) = spawned {
        tracing::warn!("could not start the tray watcher thread: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(has_ui: bool, paused: bool, muted: bool) -> State {
        State {
            has_ui,
            paused,
            muted,
            has_playlists: false,
            labels: TrayLabels::default(),
            tooltip: String::new(),
            revision: 1,
            queue: VecDeque::new(),
        }
    }

    #[test]
    fn menu_matches_the_windows_order_and_toggles_labels() {
        let rows = menu_rows(&state(true, true, false));
        let ids: Vec<i32> = rows.iter().map(|r| r.0).collect();
        assert_eq!(ids, [1000, 2000, 1001, 1002, 1005, 1003, 2001, 1004]);
        assert_eq!(rows[2].1.as_deref(), Some("Resume"));
        assert_eq!(rows[2].2, Some(true));
        assert_eq!(rows[3].1.as_deref(), Some("Mute"));
        let worker = menu_rows(&state(false, false, false));
        let ids: Vec<i32> = worker.iter().map(|r| r.0).collect();
        assert_eq!(ids, [1001, 1002, 1003, 2001, 1004]);
    }

    #[test]
    fn ids_map_to_commands_and_separators_do_not() {
        assert_eq!(command_for_id(CMD_EXIT), Some(TrayCommand::Exit));
        assert_eq!(command_for_id(SEPARATOR_TOP), None);
    }

    #[test]
    fn literal_underscores_are_not_mnemonics() {
        let props = row_props(Some("a_b"), None);
        assert_eq!(props["label"], Value::from("a__b"));
    }

    #[test]
    fn png_becomes_argb_pixmap() {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .and_then(|mut w| w.write_image_data(&[1, 2, 3, 4]))
                .unwrap();
        }
        assert_eq!(png_to_pixmap(&bytes), Some((1, 1, vec![4, 1, 2, 3])));
        assert_eq!(png_to_pixmap(b"not a png"), None);
    }
}
