//! The Widgets tab: the list of widgets on the desktop, their settings, and the process that
//! draws them (`frame-tools widgets`), which runs only while there is one to show.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use frame_widgets::config::{
    self, Config, Hover, Instance, Layout, Layouts, MAX_SCALE, MIN_SCALE, Paths, Place, Places,
};
use frame_widgets::format::SettingKind;
use frame_widgets::library::Library;
use frame_widgets::win::placement::{Area, free_spot};
use frame_widgets::win::text::installed_families;
use frame_widgets::{cities, fonts};
use serde_json::{Value, json};

use super::UiApp;
use crate::ipc::{UiToast, WidgetChange};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// A process that keeps ending is not started more often than this.
const RESTART_EVERY: Duration = Duration::from_secs(10);
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// Most widgets on the desktop at once.
const MAX_INSTANCES: usize = 40;

/// The widget process and the files it reads.
pub(super) struct WidgetHost {
    pub(super) paths: Paths,
    data: PathBuf,
    child: Option<Child>,
    started: Option<Instant>,
    /// When to look again whether it should be running.
    next_check: Instant,
}

impl WidgetHost {
    pub(super) fn new(data: PathBuf) -> Self {
        Self {
            paths: Paths::in_data_folder(&data),
            data,
            child: None,
            started: None,
            next_check: Instant::now(),
        }
    }

    pub(super) fn config(&self) -> Config {
        let mut config: Config = config::load(&self.paths.config);
        config.sanitize();
        config
    }

    /// Whether there ever was a widget: these files are written with the first one, and stay when
    /// it is removed.
    pub(super) fn ever_used(&self) -> bool {
        let paths = &self.paths;
        [&paths.config, &paths.places, &paths.layouts]
            .into_iter()
            .any(|file| file.exists())
    }

    fn running(&mut self) -> bool {
        match &mut self.child {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.started = None;
        self.next_check = Instant::now();
    }

    /// Looks again at once: the list has changed.
    fn look_again(&mut self) {
        self.started = None;
        self.next_check = Instant::now();
    }
}

impl Drop for WidgetHost {
    fn drop(&mut self) {
        // While Direct2D is still there to be told: at the end of the thread it is too late.
        crate::protocol::forget_widget_renderer();
        self.stop();
    }
}

/// A monitor, measured in widget units.
struct Screen {
    name: String,
    primary: bool,
    width: f32,
    height: f32,
    /// Where the part without the taskbar begins, and its size.
    left: f32,
    top: f32,
    work: (f32, f32),
}

fn screens() -> Vec<Screen> {
    frame_desktop_host::enumerate_monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|m| {
            let scale = m.scale_factor().max(0.1);
            let units = |pixels: i32| pixels as f32 / scale;
            Screen {
                width: units(m.bounds.right - m.bounds.left),
                height: units(m.bounds.bottom - m.bounds.top),
                left: units(m.work_area.left - m.bounds.left),
                top: units(m.work_area.top - m.bounds.top),
                work: (
                    units(m.work_area.right - m.work_area.left),
                    units(m.work_area.bottom - m.work_area.top),
                ),
                primary: m.is_primary,
                name: m.device_name,
            }
        })
        .collect()
}

/// The screen of that name, else the primary one.
fn pick<'a>(screens: &'a [Screen], name: Option<&str>) -> Option<&'a Screen> {
    screens
        .iter()
        .find(|s| Some(s.name.as_str()) == name)
        .or_else(|| screens.iter().find(|s| s.primary))
        .or_else(|| screens.first())
}

impl Screen {
    fn room_for(&self, [width, height]: [f32; 2], taken: &[Area]) -> Place {
        let work = Area {
            left: 0,
            top: 0,
            right: self.work.0 as i32,
            bottom: self.work.1 as i32,
        };
        let (x, y) = free_spot(work, width.ceil() as i32, height.ceil() as i32, taken);
        Place {
            monitor: self.name.clone(),
            x: x as f32,
            y: y as f32,
        }
    }
}

/// The parts of a screen that shown widgets cover.
fn taken(library: &Library, config: &Config, places: &Places, screen: &Screen) -> Vec<Area> {
    let areas = config
        .instances
        .iter()
        .filter(|i| i.enabled)
        .filter_map(|i| {
            let place = places.places.get(&i.id)?;
            let [w, h] = library.entries.get(&i.widget)?.widget.size;
            (place.monitor == screen.name).then(|| Area {
                left: place.x as i32,
                top: place.y as i32,
                right: (place.x + w * i.scale).ceil() as i32,
                bottom: (place.y + h * i.scale).ceil() as i32,
            })
        });
    areas.collect()
}

fn apply(instance: &mut Instance, change: WidgetChange) {
    if change.reset_settings {
        instance.settings.clear();
    }
    if let Some(scale) = change.scale.filter(|s| s.is_finite()) {
        instance.scale = scale.clamp(MIN_SCALE, MAX_SCALE);
    }
    if let Some(opacity) = change.opacity.filter(|o| o.is_finite()) {
        instance.opacity = opacity.clamp(0.1, 1.0);
    }
    instance.locked = change.locked.unwrap_or(instance.locked);
    instance.topmost = change.topmost.unwrap_or(instance.topmost);
    instance.enabled = change.enabled.unwrap_or(instance.enabled);
    instance.click_through = change.click_through.unwrap_or(instance.click_through);
    match change.hover.as_deref() {
        Some("fade") => instance.hover = Hover::Fade,
        Some("hide") => instance.hover = Hover::Hide,
        Some(_) => instance.hover = Hover::Stay,
        None => {}
    }
    instance
        .settings
        .extend(change.settings.unwrap_or_default());
}

impl UiApp {
    /// Starts the widget process when there is something to show and none is running.
    pub(super) fn keep_widgets_running(&mut self) {
        if self.session.is_none() {
            crate::protocol::forget_widget_renderer();
        } else if let Ok(mut known) = self.previews.wallpaper_workers.write() {
            let now = self.supervisor.worker_ids();
            if *known != now {
                *known = now;
            }
        }
        // Called on every turn of the event loop, so the files are not read each time.
        if Instant::now() < self.widgets.next_check || self.widgets.running() {
            return;
        }
        self.widgets.next_check = Instant::now() + LOOK_EVERY;
        if self
            .widgets
            .started
            .is_some_and(|at| at.elapsed() < RESTART_EVERY)
        {
            return;
        }
        if !self.widgets.config().instances.iter().any(|i| i.enabled) {
            return;
        }
        let exe = self.supervisor.worker_executable().to_path_buf();
        if !exe.is_file() {
            return;
        }
        let logs = crate::logs_dir();
        let _ = fs::create_dir_all(&logs);
        let log = fs::File::create(logs.join("widgets-last.log"))
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null());
        let mut command = Command::new(exe);
        command
            .arg("widgets")
            .arg("--data")
            .arg(&self.widgets.data)
            .arg("--language")
            .arg(&self.settings.language)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .creation_flags(CREATE_NO_WINDOW);
        self.widgets.started = Some(Instant::now());
        match command.spawn() {
            Ok(child) => {
                // It goes when the app goes, however the app goes.
                self.supervisor.adopt(&child);
                self.widgets.child = Some(child);
            }
            Err(err) => tracing::warn!("could not start the widgets: {err}"),
        }
    }

    /// Starts the process anew, for a new menu language.
    pub(super) fn restart_widgets(&mut self) {
        self.widgets.stop();
        self.keep_widgets_running();
    }

    fn save_widgets(&mut self, config: &Config) {
        if let Err(err) = config::save(&self.widgets.paths.config, config) {
            tracing::warn!("saving widgets: {err}");
            let message = self.tr_ui_fmt(
                "widgets.saveFailed",
                "The widgets could not be saved: {error}",
                &[("error", &err.to_string())],
            );
            self.push_state_to_ui(Some(UiToast {
                kind: "error".into(),
                message,
            }));
            return;
        }
        // A running process notices the file within a second.
        self.widgets.look_again();
        self.keep_widgets_running();
    }

    /// Sends what is on the desktop to the window; `all` adds what seldom changes: the library,
    /// the fonts and the cities.
    pub(super) fn push_widgets_to_ui(&mut self, all: bool) {
        let Some(session) = &self.session else {
            return;
        };
        let config = self.widgets.config();
        let places: Places = config::load(&self.widgets.paths.places);
        let layouts: Layouts = config::load(&self.widgets.paths.layouts);
        let screens: Vec<Value> = screens()
            .into_iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "primary": s.primary,
                    "width": s.width,
                    "height": s.height,
                    "left": s.left,
                    "top": s.top,
                    "workWidth": s.work.0,
                    "workHeight": s.work.1,
                })
            })
            .collect();
        let mut state = json!({
            "available": true,
            "instances": config.instances,
            "places": places.places,
            "layouts": layouts.layouts.keys().collect::<Vec<_>>(),
            "screens": screens,
        });
        if all {
            let library = Library::load(&self.widgets.paths.folder);
            let gallery: Vec<Value> = library
                .entries
                .values()
                .map(|entry| {
                    let w = &entry.widget;
                    json!({
                        "id": entry.id,
                        "name": w.name,
                        "description": w.description,
                        "category": w.category,
                        "set": w.set,
                        "onWallpaper": w.on_wallpaper,
                        "glass": w.elements.iter().any(frame_widgets::bind::has_glass),
                        "size": w.size,
                        "user": entry.folder.is_some(),
                        "settings": w.settings,
                        "palettes": w.palettes,
                    })
                })
                .collect();
            let broken: Vec<Value> = library
                .broken
                .iter()
                .map(|b| json!({ "id": b.id, "error": crate::i18n::translate_backend_message(&self.settings.language, &b.error) }))
                .collect();
            let ours: Vec<&str> = fonts::FAMILIES.iter().map(|(name, _)| *name).collect();
            let cities: Vec<&str> = cities::CITIES.iter().map(|(name, _)| *name).collect();
            state["library"] = gallery.into();
            state["broken"] = broken.into();
            state["ownFonts"] = json!(ours);
            state["systemFonts"] = json!(installed_families());
            state["cities"] = json!(cities);
        }
        let _ = session.webview.evaluate_script(&format!(
            "window.__frameReceiveWidgets && window.__frameReceiveWidgets({state});"
        ));
    }

    /// Puts widgets on a screen where there is room, one after another.
    pub(super) fn add_widgets(&mut self, widgets: &[String], screen: Option<&str>) {
        let library = Library::load(&self.widgets.paths.folder);
        let mut config = self.widgets.config();
        let mut places: Places = config::load(&self.widgets.paths.places);
        let screens = screens();
        for widget in widgets {
            let Some(entry) = library.entries.get(widget) else {
                continue;
            };
            if config.instances.len() >= MAX_INSTANCES {
                break;
            }
            let instance = Instance {
                id: config.new_id(widget),
                widget: widget.clone(),
                ..Instance::default()
            };
            // Left over from a widget of the same name that was removed.
            places.places.remove(&instance.id);
            if let Some(screen) = pick(&screens, screen) {
                let taken = taken(&library, &config, &places, screen);
                let place = screen.room_for(entry.widget.size, &taken);
                places.places.insert(instance.id.clone(), place);
            }
            config.instances.push(instance);
        }
        self.save_places(&places);
        self.save_widgets(&config);
        self.push_widgets_to_ui(false);
    }

    fn save_places(&self, places: &Places) {
        if let Err(err) = config::save(&self.widgets.paths.places, places) {
            tracing::warn!("saving widget places: {err}");
        }
    }

    pub(super) fn change_widget(&mut self, id: &str, change: WidgetChange) {
        let mut config = self.widgets.config();
        let Some(instance) = config.instances.iter_mut().find(|i| i.id == id) else {
            return;
        };
        apply(instance, change);
        config.sanitize();
        self.save_widgets(&config);
        self.push_widgets_to_ui(false);
    }

    /// Changes every widget at once; settings reach those that have them.
    pub(super) fn change_all_widgets(&mut self, change: &WidgetChange) {
        let library = Library::load(&self.widgets.paths.folder);
        let mut config = self.widgets.config();
        for instance in &mut config.instances {
            let mut change = change.clone();
            if let Some(settings) = &mut change.settings {
                let known = library.entries.get(&instance.widget);
                settings.retain(|key, _| {
                    known.is_some_and(|e| {
                        e.widget.on_wallpaper && e.widget.settings.iter().any(|s| s.key == *key)
                    })
                });
            }
            apply(instance, change);
        }
        config.sanitize();
        self.save_widgets(&config);
        self.push_widgets_to_ui(false);
    }

    /// Puts another design in a widget's place, with the settings both have.
    pub(super) fn swap_widget(&mut self, id: &str, widget: &str) {
        let library = Library::load(&self.widgets.paths.folder);
        let Some(entry) = library.entries.get(widget) else {
            return;
        };
        let mut config = self.widgets.config();
        let Some(instance) = config.instances.iter_mut().find(|i| i.id == id) else {
            return;
        };
        instance.widget = widget.to_string();
        // Colours belong to the design they were chosen for; a city or a name does not.
        instance.settings.retain(|key, _| {
            entry.widget.settings.iter().any(|s| {
                s.key == *key
                    && !matches!(s.kind, SettingKind::Color { .. } | SettingKind::Font { .. })
            })
        });
        self.save_widgets(&config);
        self.push_widgets_to_ui(false);
    }

    pub(super) fn duplicate_widget(&mut self, id: &str) {
        let mut config = self.widgets.config();
        let Some(mut copy) = config.instances.iter().find(|i| i.id == id).cloned() else {
            return;
        };
        if config.instances.len() >= MAX_INSTANCES {
            return;
        }
        copy.id = config.new_id(&copy.widget);
        let mut places: Places = config::load(&self.widgets.paths.places);
        if let Some(place) = places.places.get(id).cloned() {
            let beside = Place {
                x: place.x + 24.0,
                y: place.y + 24.0,
                ..place
            };
            places.places.insert(copy.id.clone(), beside);
            self.save_places(&places);
        }
        config.instances.push(copy);
        self.save_widgets(&config);
        self.push_widgets_to_ui(false);
    }

    pub(super) fn move_widget(&mut self, id: &str, monitor: String, x: f32, y: f32) {
        if !(x.is_finite() && y.is_finite()) || x.abs() > 20_000.0 || y.abs() > 20_000.0 {
            return;
        }
        let mut places: Places = config::load(&self.widgets.paths.places);
        places
            .places
            .insert(id.to_string(), Place { monitor, x, y });
        // The process that draws them watches this file.
        self.save_places(&places);
        self.push_widgets_to_ui(false);
    }

    pub(super) fn remove_widget(&mut self, id: &str) {
        let mut config = self.widgets.config();
        config.instances.retain(|i| i.id != id);
        self.save_widgets(&config);
        self.push_widgets_to_ui(false);
    }

    /// Puts a widget back that was just removed.
    pub(super) fn restore_widget(&mut self, instance: Instance, place: Option<Place>) {
        let mut config = self.widgets.config();
        if config.instances.len() >= MAX_INSTANCES
            || config.instances.iter().any(|i| i.id == instance.id)
        {
            return;
        }
        if let Some(place) = place.filter(|p| p.x.is_finite() && p.y.is_finite()) {
            let mut places: Places = config::load(&self.widgets.paths.places);
            places.places.insert(instance.id.clone(), place);
            self.save_places(&places);
        }
        config.instances.push(instance);
        config.sanitize();
        self.save_widgets(&config);
        self.push_widgets_to_ui(false);
    }

    pub(super) fn save_widget_layout(&mut self, name: &str) {
        let name: String = name.trim().chars().take(60).collect();
        if name.is_empty() {
            return;
        }
        let mut layouts: Layouts = config::load(&self.widgets.paths.layouts);
        let places: Places = config::load(&self.widgets.paths.places);
        let instances = self.widgets.config().instances;
        let places = places
            .places
            .into_iter()
            .filter(|(id, _)| instances.iter().any(|i| i.id == *id))
            .collect();
        layouts.layouts.insert(name, Layout { instances, places });
        if let Err(err) = config::save(&self.widgets.paths.layouts, &layouts) {
            tracing::warn!("saving a widget layout: {err}");
        }
        self.push_widgets_to_ui(false);
    }

    pub(super) fn load_widget_layout(&mut self, name: &str) {
        let layouts: Layouts = config::load(&self.widgets.paths.layouts);
        let Some(layout) = layouts.layouts.get(name) else {
            return;
        };
        self.save_places(&Places {
            places: layout.places.clone(),
        });
        let mut config = Config {
            instances: layout.instances.clone(),
        };
        config.sanitize();
        self.save_widgets(&config);
        self.push_widgets_to_ui(false);
    }

    pub(super) fn remove_widget_layout(&mut self, name: &str) {
        let mut layouts: Layouts = config::load(&self.widgets.paths.layouts);
        layouts.layouts.remove(name);
        if let Err(err) = config::save(&self.widgets.paths.layouts, &layouts) {
            tracing::warn!("removing a widget layout: {err}");
        }
        self.push_widgets_to_ui(false);
    }

    /// Lines the widgets up again, each on the screen it is on.
    pub(super) fn arrange_widgets(&mut self) {
        let library = Library::load(&self.widgets.paths.folder);
        let config = self.widgets.config();
        let old: Places = config::load(&self.widgets.paths.places);
        let screens = screens();
        let mut places = Places::default();
        let mut placed = Config::default();
        for instance in &config.instances {
            let on = old.places.get(&instance.id).map(|p| p.monitor.as_str());
            let (Some(screen), Some(entry)) =
                (pick(&screens, on), library.entries.get(&instance.widget))
            else {
                continue;
            };
            let taken = taken(&library, &placed, &places, screen);
            let size = entry.widget.size.map(|v| v * instance.scale);
            places
                .places
                .insert(instance.id.clone(), screen.room_for(size, &taken));
            placed.instances.push(instance.clone());
        }
        self.save_places(&places);
        self.push_widgets_to_ui(false);
    }

    pub(super) fn open_widgets_folder(&mut self) {
        let folder = &self.widgets.paths.folder;
        if let Err(err) = fs::create_dir_all(folder) {
            tracing::warn!("widgets folder: {err}");
            return;
        }
        if let Err(err) = Command::new("explorer").arg(folder).spawn() {
            tracing::warn!("opening the widgets folder: {err}");
        }
    }
}
