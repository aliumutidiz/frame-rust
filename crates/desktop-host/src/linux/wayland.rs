//! Wayland connection and registry state for the Linux desktop host.
//!
//! [`WaylandState`] is the smithay-client-toolkit state holder every protocol object
//! (windows, fractional scale, viewports) hangs off. [`connect`] opens the display named by
//! `WAYLAND_DISPLAY`, binds the globals the host needs and runs the roundtrips that populate
//! the output list. The window-related handlers live in `window.rs`.

use std::collections::HashMap;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use smithay_client_toolkit::compositor::CompositorState;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::SeatState;
use smithay_client_toolkit::seat::pointer::ThemedPointer;
use smithay_client_toolkit::shell::wlr_layer::LayerShell;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shm::Shm;
use smithay_client_toolkit::{delegate_output, delegate_registry, registry_handlers};
use wayland_client::backend::ObjectId;
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_output, wl_seat};
use wayland_client::{Connection, EventQueue, QueueHandle};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols_wlr::foreign_toplevel::v1::client::zwlr_foreign_toplevel_manager_v1::ZwlrForeignToplevelManagerV1;

use super::pointer::PointerInput;
use super::toplevel::Toplevels;
use super::window::WindowShared;
use crate::{DesktopHostError, Result};

/// Dispatch state shared by all Wayland protocol handlers of the host.
pub(crate) struct WaylandState {
    pub(crate) private_display: Option<String>,
    registry_state: RegistryState,
    output_state: OutputState,
    pub(crate) compositor_state: CompositorState,
    pub(crate) xdg_shell: Option<XdgShell>,
    pub(crate) layer_shell: Option<LayerShell>,
    /// `wp_fractional_scale_manager_v1`, when the compositor offers it.
    pub(crate) fractional_scale_manager: Option<WpFractionalScaleManagerV1>,
    /// `wp_viewporter`, when the compositor offers it.
    pub(crate) viewporter: Option<WpViewporter>,
    /// Set whenever an output appeared, changed or vanished; cleared by the host.
    outputs_dirty: bool,
    /// Per-window shared state keyed by `wl_surface` id; entries die with their window.
    windows: HashMap<ObjectId, Weak<WindowShared>>,
    /// Other applications' windows, on compositors with `zwlr_foreign_toplevel_manager_v1`.
    pub(crate) toplevels: Toplevels,
    pub(crate) seat_state: SeatState,
    pub(crate) shm: Option<Shm>,
    pub(crate) gpu_buffers: bool,
    pub(crate) pointer: Option<(wl_seat::WlSeat, ThemedPointer)>,
    pub(crate) pointer_requested: bool,
    pub(crate) pointer_input: PointerInput,
}

impl WaylandState {
    /// Returns the tracked `wl_output` / `xdg_output` state.
    pub(crate) fn output_state(&self) -> &OutputState {
        &self.output_state
    }

    /// Returns `true` when the compositor advertises `zwlr_layer_shell_v1` (backend selection).
    pub(crate) fn has_layer_shell(&self) -> bool {
        self.layer_shell.is_some()
    }

    /// Returns whether any output changed since the last call, and clears the flag.
    pub(crate) fn take_outputs_dirty(&mut self) -> bool {
        std::mem::take(&mut self.outputs_dirty)
    }

    /// Rechecks outputs on the next poll when an old surface must be retired first.
    pub(crate) fn defer_outputs(&mut self) {
        self.outputs_dirty = true;
    }

    /// Registers a window's shared state so surface-keyed events can find it.
    pub(crate) fn register_window(&mut self, surface: ObjectId, shared: &Arc<WindowShared>) {
        self.windows.retain(|_, weak| weak.strong_count() > 0);
        self.windows.insert(surface, Arc::downgrade(shared));
    }

    /// Looks up the shared state of the window that owns `surface`.
    pub(crate) fn window_shared(&self, surface: &ObjectId) -> Option<Arc<WindowShared>> {
        self.windows.get(surface).and_then(Weak::upgrade)
    }
}

/// Connects to the compositor and performs the initial roundtrips.
///
/// Two roundtrips are needed after the registry listing: the first delivers each `wl_output`'s
/// events and creates its `xdg_output`, the second delivers the `xdg_output` events.
///
/// # Errors
///
/// Returns [`DesktopHostError::Wayland`] when there is no reachable Wayland display or a
/// roundtrip fails.
pub(crate) fn connect() -> Result<(Connection, EventQueue<WaylandState>, WaylandState)> {
    let conn = Connection::connect_to_env().map_err(|err| {
        DesktopHostError::Wayland(format!("cannot connect to the Wayland display: {err}"))
    })?;
    init(conn)
}

/// The Plasma plugin hosts a nested compositor. Never fall back to the session display.
pub(crate) const PLASMA_DISPLAY: &str = "frame-rust-plasma";

pub(crate) fn connect_plasma(
    target: Option<&str>,
) -> Result<(Connection, EventQueue<WaylandState>, WaylandState)> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| DesktopHostError::Wayland("missing absolute XDG_RUNTIME_DIR".into()))?;
    // Qt aborts its host process on a socket collision. Each plugin engine
    // publishes a unique name. Ignore stale sockets after a shell restart.
    let entries =
        std::fs::read_dir(runtime).map_err(|err| DesktopHostError::Wayland(err.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut last_error = None;
    let mut found = false;
    let mut candidates = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !is_plasma_socket(&name) || !entry.file_type().ok()?.is_socket() {
                return None;
            }
            Some((name, super::connect_unix(&entry.path()).ok()?))
        })
        .peekable();
    while let Some((name, socket)) = candidates.next() {
        // A previous plugin instance can still accept connections without
        // answering. Reserve time for another display within the same deadline.
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout = if candidates.peek().is_some() {
            remaining / 2
        } else {
            remaining
        };
        let (conn, queue, mut state) = match init_plasma(socket, timeout) {
            Ok(display) => display,
            Err(err) => {
                last_error = Some(err);
                if Instant::now() >= deadline {
                    break;
                }
                continue;
            }
        };
        let outputs = state.output_state();
        let matches = outputs
            .outputs()
            .filter_map(|o| outputs.info(&o))
            .any(|info| {
                if info.make != PLASMA_DISPLAY || info.model.is_empty() {
                    return false;
                }
                found = true;
                target.is_none_or(|t| info.model.eq_ignore_ascii_case(t))
            });
        if matches {
            // GTK must open the same nested display for web wallpapers.
            state.private_display = Some(name);
            return Ok((conn, queue, state));
        }
    }
    if found {
        return Err(DesktopHostError::NoMonitorsFound);
    }
    if let Some(err) = last_error {
        return Err(err);
    }
    Err(DesktopHostError::Wayland(
        "install the Frame Plasma wallpaper plugin and select Frame in Desktop and Wallpaper settings. If Frame is already selected, log out and back in to reload the Plasma plugin".into(),
    ))
}

/// Registry discovery and output roundtrips block inside libwayland. Interrupt only
/// this private connection if Plasma accepts it but stops processing requests.
fn init_plasma(
    socket: UnixStream,
    timeout: Duration,
) -> Result<(Connection, EventQueue<WaylandState>, WaylandState)> {
    let wayland_error = |err: std::io::Error| DesktopHostError::Wayland(err.to_string());
    let guard = socket.try_clone().map_err(wayland_error)?;
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::Builder::new()
        .name("plasma-handshake".into())
        .spawn(move || {
            if matches!(
                wait.recv_timeout(timeout),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                let _ = guard.shutdown(std::net::Shutdown::Both);
                return true;
            }
            false
        })
        .map_err(wayland_error)?;
    let result = Connection::from_socket(socket)
        .map_err(|err| DesktopHostError::Wayland(err.to_string()))
        .and_then(init);
    drop(done);
    if watchdog.join().unwrap_or(false) {
        return Err(DesktopHostError::Wayland(
            "Plasma wallpaper compositor did not respond during startup".into(),
        ));
    }
    result
}

fn is_plasma_socket(name: &str) -> bool {
    name.strip_prefix(PLASMA_DISPLAY)
        .and_then(|s| s.strip_prefix('-'))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn init(conn: Connection) -> Result<(Connection, EventQueue<WaylandState>, WaylandState)> {
    let (globals, mut queue) = registry_queue_init::<WaylandState>(&conn).map_err(|err| {
        DesktopHostError::Wayland(format!("cannot read the Wayland registry: {err}"))
    })?;
    let qh = queue.handle();
    let compositor_state = CompositorState::bind(&globals, &qh).map_err(|err| {
        DesktopHostError::Wayland(format!("compositor lacks wl_compositor: {err}"))
    })?;
    let xdg_shell = XdgShell::bind(&globals, &qh).ok();
    let layer_shell = LayerShell::bind(&globals, &qh).ok();
    let fractional_scale_manager = globals.bind(&qh, 1..=1, ()).ok();
    let viewporter = globals.bind(&qh, 1..=1, ()).ok();
    let mut state = WaylandState {
        private_display: None,
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        compositor_state,
        xdg_shell,
        fractional_scale_manager,
        viewporter,
        layer_shell,
        outputs_dirty: false,
        windows: HashMap::new(),
        toplevels: Toplevels::default(),
        seat_state: SeatState::new(&globals, &qh),
        gpu_buffers: globals.contents().with_list(|list| {
            list.iter()
                .any(|g| matches!(g.interface.as_str(), "zwp_linux_dmabuf_v1" | "wl_drm"))
        }),
        shm: Shm::bind(&globals, &qh).ok(),
        pointer: None,
        pointer_requested: false,
        pointer_input: PointerInput::default(),
    };
    let roundtrip = |queue: &mut EventQueue<WaylandState>, state: &mut WaylandState| {
        queue
            .roundtrip(state)
            .map_err(|err| DesktopHostError::Wayland(format!("Wayland roundtrip failed: {err}")))
    };
    for _ in 0..2 {
        roundtrip(&mut queue, &mut state)?;
    }
    // Bound after the outputs, so that `output_enter` can name them.
    state.toplevels.available = globals
        .bind::<ZwlrForeignToplevelManagerV1, _, _>(&qh, 1..=3, ())
        .is_ok();
    if state.toplevels.available {
        roundtrip(&mut queue, &mut state)?;
    }
    Ok((conn, queue, state))
}

impl OutputHandler for WaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        self.outputs_dirty = true;
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        self.outputs_dirty = true;
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
        self.outputs_dirty = true;
    }
}

impl ProvidesRegistryState for WaylandState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

delegate_output!(WaylandState);
delegate_registry!(WaylandState);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plugin_socket_names_are_candidates() {
        assert!(is_plasma_socket("frame-rust-plasma-12345"));
        for name in [
            "wayland-0",
            "frame-rust-plasma-",
            "frame-rust-plasma-123.lock",
            "other-frame-rust-plasma-1",
        ] {
            assert!(!is_plasma_socket(name));
        }
    }
}
