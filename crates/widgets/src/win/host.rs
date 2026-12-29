//! The widgets on the desktop: one layered window each, under one timer.
//!
//! Window procedures only record what happened; the host acts on it afterwards, so that no call
//! into Windows runs while the host is borrowed by a procedure that Windows calls back into.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use frame_audio::MediaTransportCommand;
use windows::Win32::Foundation::{
    COLORREF, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::{AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{
    QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::placement::{self, Area};
use super::preview::pictures;
use super::render::{Pictures, Renderer, ViewState};
use super::scenery::Scenery;
use super::sources::{Sources, names, set_cities};
use super::surface::Surface;
use super::weather;
use crate::backdrop::Backdrop;
use crate::bind;
use crate::config::{self, Config, Hover, Instance, MAX_SCALE, MIN_SCALE, Paths, Place, Places};
use crate::format::{Action, Kind};
use crate::library::{Entry, Library};
use crate::value::Values;

const CONTROLLER_CLASS: PCWSTR = w!("FrameRustWidgetsHost");
const WIDGET_CLASS: PCWSTR = w!("FrameRustWidget");
const TIMER: usize = 1;
const WM_EVENTS: u32 = WM_APP + 1;
/// Sent by `WM_MOUSELEAVE` tracking.
const WM_MOUSE_LEFT: u32 = 0x02A3;

/// How often sources are read, and how often while bars move or nothing is seen.
const TICK: u32 = 200;
const ANIMATED_TICK: u32 = 33;
const HIDDEN_TICK: u32 = 1000;
/// How often the pointer is looked for when a widget gives way to it.
const HOVER_TICK: u32 = 80;

/// How the host is started.
#[derive(Debug, Clone)]
pub struct Options {
    pub paths: Paths,
    /// Language of the right-click menu, such as `tr`.
    pub language: String,
    /// Stop after this long, for tests.
    pub max_seconds: Option<u64>,
}

/// What a window procedure saw.
#[derive(Debug, Clone, Copy)]
enum Event {
    Click(isize, i32, i32),
    Menu(isize),
    Moved(isize),
    Hover(isize, i32, i32),
    Leave(isize),
    Redraw(isize),
    Displays,
    /// Explorer started again: the windows it owned are gone.
    Shell,
}

/// What a window procedure needs to answer by itself.
#[derive(Default)]
struct Shared {
    /// Buttons, in the window's pixels.
    buttons: Vec<Area>,
    locked: bool,
    /// Edges a dragged window snaps to, and how near they have to be.
    others: Vec<Area>,
    work: Option<Area>,
    within: i32,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static SHARED: RefCell<BTreeMap<isize, Shared>> = const { RefCell::new(BTreeMap::new()) };
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    static CONTROLLER: Cell<isize> = const { Cell::new(0) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    /// Where in the dragged window the pointer took hold of it.
    static GRAB: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}

struct Widget {
    instance: Instance,
    entry: Entry,
    pictures: Pictures,
    paths: BTreeSet<String>,
    /// Whether the wallpaper shows through some of it.
    glass: bool,
    window: HWND,
    surface: Option<Surface>,
    drawn: Option<u64>,
    /// For one that moves with the sound: what stands before the first part that does, with the
    /// signature it was drawn for.
    still: Option<(u64, Vec<u8>)>,
    state: ViewState,
    /// Pixels per design unit of the widget: the monitor's scale times the user's.
    scale: f32,
    /// Under a full screen program.
    covered: bool,
    /// How much of its opacity is shown, less while the pointer is on one that gives way.
    shown: f32,
}

impl Widget {
    /// What `shown` is on its way to.
    fn goal(&self, pointer: POINT) -> f32 {
        if self.instance.hover == Hover::Stay {
            return 1.0;
        }
        let here = window_area(self.window);
        let over = pointer.x >= here.left
            && pointer.x < here.right
            && pointer.y >= here.top
            && pointer.y < here.bottom;
        match self.instance.hover {
            Hover::Fade if over => 0.2,
            Hover::Hide if over => 0.0,
            _ => 1.0,
        }
    }

    fn blend(&self) -> BLENDFUNCTION {
        BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (self.instance.opacity * self.shown * 255.0).round() as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        }
    }

    /// Lets the pointer through to what is behind, or not.
    fn pass_clicks(&self) {
        let pass =
            self.instance.click_through || (self.instance.hover == Hover::Hide && self.shown < 0.5);
        // SAFETY: changing a style of this thread's own window.
        unsafe {
            let style = GetWindowLongPtrW(self.window, GWL_EXSTYLE);
            let bit = WS_EX_TRANSPARENT.0 as isize;
            let wanted = if pass { style | bit } else { style & !bit };
            if wanted != style {
                SetWindowLongPtrW(self.window, GWL_EXSTYLE, wanted);
            }
        }
    }
}

struct Host {
    paths: Paths,
    language: String,
    controller: HWND,
    renderer: Renderer,
    sources: Sources,
    values: Values,
    widgets: Vec<Widget>,
    scenery: Scenery,
    seen: Stamp,
    /// When to make the windows again, after Explorer restarted.
    rebuild: Option<Instant>,
    checked: Instant,
    interval: u32,
    deadline: Option<Instant>,
}

fn area(rect: RECT) -> Area {
    Area {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn window_area(window: HWND) -> Area {
    let mut rect = RECT::default();
    // SAFETY: an out parameter; a window that is gone leaves it zeroed.
    unsafe {
        let _ = GetWindowRect(window, &mut rect);
    }
    area(rect)
}

fn key(window: HWND) -> isize {
    window.0 as isize
}

fn post(event: Event) {
    EVENTS.with_borrow_mut(|events| events.push(event));
}

fn wake(controller: HWND) {
    // SAFETY: posting to a window of this thread.
    unsafe {
        let _ = PostMessageW(Some(controller), WM_EVENTS, WPARAM(0), LPARAM(0));
    }
}

fn controller() -> Option<HWND> {
    let window = CONTROLLER.get();
    (window != 0).then_some(HWND(window as *mut core::ffi::c_void))
}

/// When the list of widgets and the user's own widget files were last written.
type Stamp = [Option<SystemTime>; 3];

fn modified(path: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

struct MonitorArea {
    name: String,
    work: Area,
    bounds: Area,
    /// Pixels per design unit.
    scale: f32,
    primary: bool,
}

fn monitors() -> Vec<MonitorArea> {
    let to_area = |r: frame_desktop_host::PixelRect| Area {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    };
    frame_desktop_host::monitor::enumerate_monitors()
        .map(|list| {
            list.into_iter()
                .map(|m| MonitorArea {
                    scale: m.scale_factor(),
                    primary: m.is_primary,
                    work: to_area(m.work_area),
                    bounds: to_area(m.bounds),
                    name: m.device_name,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The monitor holding the centre of `at`, else the primary one.
fn monitor_of(monitors: &[MonitorArea], at: Area) -> Option<&MonitorArea> {
    let (x, y) = (at.left + at.width() / 2, at.top + at.height() / 2);
    monitors
        .iter()
        .find(|m| {
            x >= m.bounds.left && x < m.bounds.right && y >= m.bounds.top && y < m.bounds.bottom
        })
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first())
}

/// The window in front when it fills a monitor, which is then left alone.
fn full_screen() -> Option<Area> {
    // SAFETY: read-only queries about the foreground window.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() || window == GetShellWindow() || window == GetDesktopWindow() {
            return None;
        }
        let mut class = [0u16; 64];
        let length = GetClassNameW(window, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..length.min(64)]);
        if matches!(class.as_str(), "Progman" | "WorkerW") || class.starts_with("FrameRust") {
            return None;
        }
        Some(window_area(window))
    }
}

/// An exclusive full screen game or a presentation.
fn presenting() -> bool {
    // SAFETY: a read-only shell query.
    unsafe { SHQueryUserNotificationState() }
        .is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE)
}

struct Menu {
    lock: &'static str,
    unlock: &'static str,
    top: &'static str,
    size: &'static str,
    remove: &'static str,
    open: &'static str,
}

fn menu_texts(language: &str) -> Menu {
    let (lock, unlock, top, size, remove, open) =
        match language.split(['-', '_']).next().unwrap_or("en") {
            "tr" => (
                "Kilitle",
                "Kilidi aç",
                "Hep üstte",
                "Boyut",
                "Widget'ı kaldır",
                "frame-rust'ı aç",
            ),
            "zh" => (
                "锁定",
                "解锁",
                "总在最前",
                "大小",
                "移除小组件",
                "打开 frame-rust",
            ),
            "es" => (
                "Bloquear",
                "Desbloquear",
                "Siempre visible",
                "Tamaño",
                "Quitar widget",
                "Abrir frame-rust",
            ),
            "ru" => (
                "Закрепить",
                "Открепить",
                "Поверх окон",
                "Размер",
                "Убрать виджет",
                "Открыть frame-rust",
            ),
            "fr" => (
                "Verrouiller",
                "Déverrouiller",
                "Garder au premier plan",
                "Taille",
                "Retirer le widget",
                "Ouvrir frame-rust",
            ),
            "vi" => (
                "Khoá",
                "Mở khoá",
                "Luôn ở trên cùng",
                "Kích thước",
                "Gỡ widget",
                "Mở frame-rust",
            ),
            "ar" => (
                "قفل",
                "إلغاء القفل",
                "دائمًا في المقدمة",
                "الحجم",
                "إزالة الأداة",
                "افتح frame-rust",
            ),
            "fa" => (
                "قفل کردن",
                "باز کردن قفل",
                "همیشه رو",
                "اندازه",
                "حذف ابزارک",
                "باز کردن frame-rust",
            ),
            _ => (
                "Lock",
                "Unlock",
                "Keep on top",
                "Size",
                "Remove widget",
                "Open frame-rust",
            ),
        };
    Menu {
        lock,
        unlock,
        top,
        size,
        remove,
        open,
    }
}

const MENU_LOCK: usize = 1;
const MENU_TOP: usize = 2;
const MENU_REMOVE: usize = 3;
const MENU_OPEN: usize = 4;
/// Ids from here on are sizes in percent.
const MENU_SIZE: usize = 100;
const SIZES: [usize; 6] = [75, 100, 125, 150, 175, 200];

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// Shows the right-click menu and returns what was chosen. Runs a modal loop.
fn choose(owner: HWND, instance: &Instance, language: &str) -> usize {
    let texts = menu_texts(language);
    // SAFETY: the menu is built from nul-terminated strings that outlive the calls, shown over
    // this thread's window and destroyed afterwards.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        let Ok(sizes) = CreatePopupMenu() else {
            let _ = DestroyMenu(menu);
            return 0;
        };
        let checked = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
        let add = |menu: HMENU, id: usize, text: &str, flags: MENU_ITEM_FLAGS| {
            let text = wide(text);
            let _ = AppendMenuW(menu, MF_STRING | flags, id, PCWSTR(text.as_ptr()));
        };
        add(
            menu,
            MENU_LOCK,
            if instance.locked {
                texts.unlock
            } else {
                texts.lock
            },
            MF_UNCHECKED,
        );
        add(menu, MENU_TOP, texts.top, checked(instance.topmost));
        for percent in SIZES {
            let now = (instance.scale * 100.0).round() as usize;
            add(
                sizes,
                MENU_SIZE + percent,
                &format!("{percent}%"),
                checked(now == percent),
            );
        }
        let size = wide(texts.size);
        let _ = AppendMenuW(menu, MF_POPUP, sizes.0 as usize, PCWSTR(size.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(menu, MENU_OPEN, texts.open, MF_UNCHECKED);
        add(menu, MENU_REMOVE, texts.remove, MF_UNCHECKED);
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        // Without the foreground, a click elsewhere would not close the menu.
        let _ = SetForegroundWindow(owner);
        let chosen = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            None,
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        chosen.0 as usize
    }
}

/// Opens the app, which the host stands next to.
fn open_app() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(folder) = exe.parent() else { return };
    let above = folder.parent().unwrap_or(folder);
    let found: Option<PathBuf> = [
        above.join("frame-rust.exe"),
        folder.join("frame-ui.exe"),
        folder.join("frame-rust.exe"),
    ]
    .into_iter()
    .find(|path| path.is_file());
    if let Some(app) = found
        && let Err(err) = std::process::Command::new(app).spawn()
    {
        tracing::warn!("could not open the app: {err}");
    }
}

impl Host {
    fn stamp(&self) -> Stamp {
        let newest = std::fs::read_dir(&self.paths.folder)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|folder| modified(&folder.path().join("widget.json")))
            .max();
        [
            modified(&self.paths.config),
            modified(&self.paths.places),
            newest,
        ]
    }

    fn config(&self) -> Config {
        let mut config: Config = config::load(&self.paths.config);
        config.sanitize();
        config
    }

    /// Makes the windows match the list of shown widgets.
    fn reload(&mut self) {
        self.seen = self.stamp();
        self.renderer.type_.forget_folders();
        let config = self.config();
        let shown: Vec<Instance> = config.instances.into_iter().filter(|i| i.enabled).collect();
        let ids = shown.iter().map(|i| i.widget.clone()).collect();
        let library = Library::only(&self.paths.folder, &ids);
        for broken in &library.broken {
            tracing::warn!("widget {}: {}", broken.id, broken.error);
        }
        if shown.is_empty() {
            // Nothing to show: the app starts the process again when there is.
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
        }
        let mut old: BTreeMap<String, Widget> = std::mem::take(&mut self.widgets)
            .into_iter()
            .map(|w| (w.instance.id.clone(), w))
            .collect();
        for instance in shown {
            let before = old.remove(&instance.id);
            let entry = library.entries.get(&instance.widget).cloned().or_else(|| {
                // A file with a mistake while it is being edited keeps what it showed before.
                let broken = library.broken.iter().any(|b| b.id == instance.widget);
                before.as_ref().filter(|_| broken).map(|w| w.entry.clone())
            });
            let widget = match (before, entry) {
                (Some(mut widget), Some(entry))
                    if widget.entry.id == entry.id
                        && widget.instance.topmost == instance.topmost =>
                {
                    widget.instance = instance;
                    widget.pictures = pictures(&entry);
                    widget.paths = bind::paths(&entry.widget);
                    widget.glass = entry.widget.elements.iter().any(bind::has_glass);
                    widget.entry = entry;
                    widget.drawn = None;
                    widget.still = None;
                    Some(widget)
                }
                (before, entry) => {
                    if let Some(before) = before {
                        destroy(before.window);
                    }
                    entry.and_then(|entry| self.create(instance, entry))
                }
            };
            self.widgets.extend(widget);
        }
        for gone in old.into_values() {
            destroy(gone.window);
        }
        let paths: BTreeSet<String> = self
            .widgets
            .iter()
            .flat_map(|w| w.paths.iter().cloned())
            .collect();
        self.sources.require(&paths);
        self.sources.read(&mut self.values);
        self.place_all();
    }

    /// Makes every window anew.
    fn rebuild(&mut self) {
        for widget in std::mem::take(&mut self.widgets) {
            destroy(widget.window);
        }
        self.reload();
    }

    fn create(&mut self, instance: Instance, entry: Entry) -> Option<Widget> {
        let topmost = if instance.topmost {
            WS_EX_TOPMOST
        } else {
            WINDOW_EX_STYLE(0)
        };
        // SAFETY: a popup of the registered class, owned by the desktop unless it stays on top,
        // so that "show desktop" leaves it on screen.
        let window = unsafe {
            let owner = if instance.topmost {
                None
            } else {
                FindWindowW(w!("Progman"), PCWSTR::null()).ok()
            };
            let title = wide(&entry.widget.name);
            let module = GetModuleHandleW(None).ok()?;
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | topmost,
                WIDGET_CLASS,
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner,
                None,
                Some(module.into()),
                None,
            )
            .ok()?
        };
        Some(Widget {
            pictures: pictures(&entry),
            paths: bind::paths(&entry.widget),
            glass: entry.widget.elements.iter().any(bind::has_glass),
            instance,
            entry,
            window,
            surface: None,
            drawn: None,
            still: None,
            state: ViewState::default(),
            scale: 1.0,
            covered: false,
            shown: 1.0,
        })
    }

    /// Puts every window where it was left, or in a free spot, and draws it.
    fn place_all(&mut self) {
        let screens = monitors();
        let mut places: Places = config::load(&self.paths.places);
        let mut added = false;
        let mut taken: Vec<Area> = Vec::new();
        // Those with a place first, so that new ones keep clear of them.
        let mut order: Vec<usize> = (0..self.widgets.len()).collect();
        order.sort_by_key(|&i| !places.places.contains_key(&self.widgets[i].instance.id));
        for i in order {
            let widget = &mut self.widgets[i];
            let place = places.places.get(&widget.instance.id);
            let monitor = place
                .and_then(|p| screens.iter().find(|m| m.name == p.monitor))
                .or_else(|| screens.iter().find(|m| m.primary))
                .or_else(|| screens.first());
            let Some(monitor) = monitor else { continue };
            widget.scale = monitor.scale * widget.instance.scale.clamp(MIN_SCALE, MAX_SCALE);
            let [w, h] = widget.entry.widget.size;
            let (width, height) = (
                (w * widget.scale).ceil() as i32,
                (h * widget.scale).ceil() as i32,
            );
            let (x, y) = match place {
                Some(p) => (
                    monitor.work.left + (p.x * monitor.scale).round() as i32,
                    monitor.work.top + (p.y * monitor.scale).round() as i32,
                ),
                None => placement::free_spot(monitor.work, width, height, &taken),
            };
            if place.is_none() {
                // Remembered, so that it stays when others come and go.
                added = true;
                places.places.insert(
                    widget.instance.id.clone(),
                    Place {
                        monitor: monitor.name.clone(),
                        x: (x - monitor.work.left) as f32 / monitor.scale,
                        y: (y - monitor.work.top) as f32 / monitor.scale,
                    },
                );
            }
            // Kept reachable when the screen has shrunk since.
            let x = x.clamp(
                monitor.work.left,
                (monitor.work.right - width).max(monitor.work.left),
            );
            let y = y.clamp(
                monitor.work.top,
                (monitor.work.bottom - height).max(monitor.work.top),
            );
            taken.push(Area {
                left: x,
                top: y,
                right: x + width,
                bottom: y + height,
            });
            widget.drawn = None;
            let after = if widget.instance.topmost {
                HWND_TOPMOST
            } else {
                HWND_BOTTOM
            };
            // SAFETY: moving this thread's own window.
            unsafe {
                let _ = SetWindowPos(
                    widget.window,
                    Some(after),
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE,
                );
            }
        }
        if added && let Err(err) = config::save(&self.paths.places, &places) {
            tracing::warn!("saving widget places: {err}");
        }
        self.seen = self.stamp();
        for i in 0..self.widgets.len() {
            self.share(i, &screens);
            self.widgets[i].pass_clicks();
        }
        self.draw_due();
        for widget in &self.widgets {
            if !widget.covered {
                // SAFETY: showing this thread's own window without taking the focus.
                unsafe {
                    let _ = ShowWindow(widget.window, SW_SHOWNOACTIVATE);
                }
            }
        }
    }

    /// Records what the window procedure of widget `i` needs.
    fn share(&self, i: usize, screens: &[MonitorArea]) {
        let widget = &self.widgets[i];
        let here = window_area(widget.window);
        let buttons = buttons(widget, &self.values_for(widget));
        let others = self
            .widgets
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, w)| window_area(w.window))
            .collect();
        let monitor = monitor_of(screens, here);
        SHARED.with_borrow_mut(|shared| {
            shared.insert(
                key(widget.window),
                Shared {
                    buttons,
                    locked: widget.instance.locked,
                    others,
                    work: monitor.map(|m| m.work),
                    within: monitor.map_or(12, |m| (12.0 * m.scale) as i32),
                },
            );
        });
    }

    fn values_for(&self, widget: &Widget) -> Values {
        let mut values = self.values.clone();
        widget
            .instance
            .apply_settings(&widget.entry.widget, &mut values);
        set_cities(&widget.entry.widget, &mut values);
        values.show_month(widget.state.month_offset);
        if widget.glass {
            values.backdrop = self.behind(widget);
        }
        if widget.paths.iter().any(|p| p.starts_with("countdown.")) {
            let target = match values.get("settings.date") {
                Some(crate::value::Value::Text(text)) => text,
                _ => String::new(),
            };
            values.count_down(&target);
        }
        if widget.paths.iter().any(|p| p.starts_with("weather.")) {
            let text = |key: &str| match values.get(key) {
                Some(crate::value::Value::Text(text)) => text,
                _ => String::new(),
            };
            let city = text("settings.city");
            let imperial = text("settings.units") == "imperial";
            let reading = self.sources.weather.reading(&city, self.sources.language());
            weather::write(reading.as_ref(), imperial, &mut values);
        }
        values
    }

    /// Draws the windows whose picture would change.
    /// The wallpaper where the widget is.
    fn behind(&self, widget: &Widget) -> Option<Backdrop> {
        let screens = monitors();
        let here = window_area(widget.window);
        let screen = monitor_of(&screens, here)?;
        let scene = self.scenery.of(&screen.name)?;
        let share = scene.width as f32 / screen.bounds.width().max(1) as f32;
        Some(Backdrop {
            scene: std::sync::Arc::clone(scene),
            at: [
                (here.left - screen.bounds.left) as f32 * share,
                (here.top - screen.bounds.top) as f32 * share,
            ],
            scale: widget.scale * share,
        })
    }

    /// Keeps the pictures behind glass up to date; `true` when one changed.
    fn follow_wallpaper(&mut self) -> bool {
        if !self.widgets.iter().any(|w| w.glass && !w.covered) {
            return false;
        }
        let screens: Vec<_> = monitors()
            .into_iter()
            .map(|m| (m.name, m.bounds.width() as u32, m.bounds.height() as u32))
            .collect();
        self.scenery.follow(&screens)
    }

    fn draw_due(&mut self) {
        self.draw(|_| true);
    }

    /// As `draw_due`, of the widgets `which` picks.
    fn draw(&mut self, which: impl Fn(&Widget) -> bool) {
        for i in 0..self.widgets.len() {
            if self.widgets[i].covered || !which(&self.widgets[i]) {
                continue;
            }
            let values = self.values_for(&self.widgets[i]);
            // Shown with its glass clear at once, not grey for a moment first.
            if self.widgets[i].glass && values.backdrop.is_none() && !self.scenery.gave_up() {
                continue;
            }
            let signature = signature(&self.widgets[i], &values);
            if self.widgets[i].drawn == Some(signature) {
                continue;
            }
            if self.paint(i, &values) {
                self.widgets[i].drawn = Some(signature);
            }
        }
    }

    fn paint(&mut self, i: usize, values: &Values) -> bool {
        let widget = &mut self.widgets[i];
        let [w, h] = widget.entry.widget.size;
        let (width, height) = (
            (w * widget.scale).ceil() as u32,
            (h * widget.scale).ceil() as u32,
        );
        if widget
            .surface
            .as_ref()
            .is_none_or(|s| s.width() != width || s.height() != height)
        {
            widget.surface = Surface::new(width, height).ok();
        }
        self.renderer
            .type_
            .use_folder(widget.entry.folder.as_deref(), &widget.entry.widget.fonts);
        let Some(surface) = widget.surface.take() else {
            return false;
        };
        let shown = self.paint_on(i, values, &surface);
        self.widgets[i].surface = Some(surface);
        shown
    }

    /// Draws widget `i` on its surface and shows it.
    fn paint_on(&mut self, i: usize, values: &Values, surface: &Surface) -> bool {
        let widget = &mut self.widgets[i];
        // An instrument's case is drawn once; with every sound only its needles and lamps are.
        let count = widget.entry.widget.elements.len();
        let still = first_loud(&widget.entry.widget).filter(|first| *first > 0);
        let mut from = 0;
        if let Some(first) = still {
            let now = signature_of(widget, values, 0..first);
            match &widget.still {
                Some((then, pixels)) if *then == now => {
                    surface.restore(pixels);
                    from = first;
                }
                _ => {
                    let drawn = self.renderer.draw_part(
                        surface,
                        &widget.entry.widget,
                        0..first,
                        values,
                        &widget.pictures,
                        widget.scale,
                        widget.state,
                    );
                    if drawn.is_ok() {
                        widget.still = Some((now, surface.pixels().to_vec()));
                        from = first;
                    }
                }
            }
        }
        if let Err(err) = self.renderer.draw_part(
            surface,
            &widget.entry.widget,
            from..count,
            values,
            &widget.pictures,
            widget.scale,
            widget.state,
        ) {
            tracing::warn!("drawing {}: {err}", widget.entry.id);
            if let Ok(renderer) = Renderer::new() {
                self.renderer = renderer;
            }
            return false;
        }
        // Which buttons are there can change with what is drawn.
        let shown = buttons(widget, values);
        SHARED.with_borrow_mut(|shared| {
            if let Some(entry) = shared.get_mut(&key(widget.window)) {
                entry.buttons = shown;
            }
        });
        let blend = widget.blend();
        let size = surface.size();
        let origin = POINT::default();
        // SAFETY: the surface's DC holds `size` premultiplied pixels for this thread's window.
        unsafe {
            UpdateLayeredWindow(
                widget.window,
                None,
                None,
                Some(&size),
                Some(surface.dc()),
                Some(&origin),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .is_ok()
        }
    }

    /// Hides widgets a full screen program covers and shows them again after.
    fn check_covered(&mut self) {
        let full = full_screen();
        let presenting = presenting();
        let screens = monitors();
        let mut uncovered = Vec::new();
        for widget in &mut self.widgets {
            let here = window_area(widget.window);
            let covered = presenting
                || full.is_some_and(|front| {
                    monitor_of(&screens, here).is_some_and(|m| {
                        front.left <= m.bounds.left
                            && front.top <= m.bounds.top
                            && front.right >= m.bounds.right
                            && front.bottom >= m.bounds.bottom
                    })
                });
            if covered != widget.covered {
                widget.covered = covered;
                widget.drawn = None;
                if covered {
                    // SAFETY: hiding this thread's own window.
                    unsafe {
                        let _ = ShowWindow(widget.window, SW_HIDE);
                    }
                } else {
                    uncovered.push(widget.window);
                }
            }
        }
        self.sources.pause(self.widgets.iter().all(|w| w.covered));
        if !uncovered.is_empty() {
            // Drawn first, so that nothing stale is seen.
            self.sources.read(&mut self.values);
            self.draw_due();
            for window in uncovered {
                // SAFETY: showing this thread's own window without taking the focus.
                unsafe {
                    let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                }
            }
        }
    }

    /// Fades the widgets that give way to the pointer; true while one is on its way.
    fn give_way(&mut self) -> bool {
        let mut pointer = POINT::default();
        // SAFETY: an out parameter.
        unsafe {
            let _ = GetCursorPos(&mut pointer);
        }
        let mut moving = false;
        for widget in &mut self.widgets {
            let goal = widget.goal(pointer);
            if widget.covered || (widget.shown - goal).abs() < 0.01 {
                continue;
            }
            let step = (goal - widget.shown).clamp(-0.2, 0.2);
            widget.shown += step;
            moving = true;
            let blend = widget.blend();
            // SAFETY: changes only how solid this thread's own window is.
            unsafe {
                let _ = UpdateLayeredWindow(
                    widget.window,
                    None,
                    None,
                    None,
                    None,
                    None,
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
            }
            widget.pass_clicks();
        }
        moving
    }

    fn tick(&mut self) {
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            return;
        }
        if self.rebuild.is_some_and(|at| Instant::now() >= at) {
            self.rebuild = None;
            self.rebuild();
        }
        if self.checked.elapsed() >= Duration::from_millis(900) {
            self.checked = Instant::now();
            if self.stamp() != self.seen {
                self.reload();
            }
            self.check_covered();
        }
        let hidden = self.widgets.iter().all(|w| w.covered);
        if !hidden {
            let changed = self.sources.read(&mut self.values);
            if self.follow_wallpaper() && !changed.readings {
                self.draw(|widget| widget.glass);
            }
            if changed.readings {
                self.draw_due();
            } else if changed.sound {
                self.draw(|widget| widget.paths.iter().any(|p| p.starts_with("audio.")));
            }
        }
        let gives_way = !hidden && self.widgets.iter().any(|w| w.instance.hover != Hover::Stay);
        let fading = gives_way && self.give_way();
        let interval = if hidden {
            HIDDEN_TICK
        } else if self.sources.animates() || fading {
            ANIMATED_TICK
        } else if gives_way {
            HOVER_TICK
        } else {
            TICK
        };
        if interval != self.interval {
            self.interval = interval;
            // SAFETY: replaces this window's timer.
            unsafe { SetTimer(Some(self.controller), TIMER, interval, None) };
        }
    }

    fn find(&self, window: isize) -> Option<usize> {
        self.widgets.iter().position(|w| key(w.window) == window)
    }

    /// The button of widget `i` under a point of its window.
    fn button_at(&self, i: usize, x: i32, y: i32) -> Option<(usize, Action)> {
        let widget = &self.widgets[i];
        let values = self.values_for(widget);
        let (x, y) = (x as f32 / widget.scale, y as f32 / widget.scale);
        widget
            .entry
            .widget
            .elements
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, e)| {
                let Kind::Button { action, .. } = e.kind else {
                    return None;
                };
                let (x, y) = turned(e, (x, y), &values, true);
                let inside = x >= e.x && x < e.x + e.w && y >= e.y && y < e.y + e.h;
                (inside && e.visible.as_ref().is_none_or(|c| bind::holds(c, &values)))
                    .then_some((index, action))
            })
    }

    fn click(&mut self, i: usize, x: i32, y: i32) {
        let Some((_, action)) = self.button_at(i, x, y) else {
            return;
        };
        match action {
            Action::MediaPrevious => self.sources.media_command(MediaTransportCommand::Previous),
            Action::MediaToggle => self.sources.media_command(MediaTransportCommand::PlayPause),
            Action::MediaNext => self.sources.media_command(MediaTransportCommand::Next),
            Action::CalendarPrevious => self.widgets[i].state.month_offset -= 1,
            Action::CalendarNext => self.widgets[i].state.month_offset += 1,
            Action::CalendarToday => self.widgets[i].state.month_offset = 0,
        }
        self.widgets[i].drawn = None;
        self.draw_due();
    }

    /// Changes the instance of widget `i` in the file the app writes too.
    fn change(&mut self, i: usize, change: impl FnOnce(&mut Instance)) {
        let id = self.widgets[i].instance.id.clone();
        let mut config = self.config();
        if let Some(instance) = config.instances.iter_mut().find(|x| x.id == id) {
            change(instance);
        }
        self.save_config(&config);
    }

    fn save_config(&mut self, config: &Config) {
        if let Err(err) = config::save(&self.paths.config, config) {
            tracing::warn!("saving widgets: {err}");
        }
        self.reload();
    }

    fn remove(&mut self, i: usize) {
        let id = self.widgets[i].instance.id.clone();
        let mut config = self.config();
        config.instances.retain(|x| x.id != id);
        self.save_config(&config);
    }

    /// Records where a dragged widget was left.
    fn moved(&mut self, i: usize) {
        let screens = monitors();
        let here = window_area(self.widgets[i].window);
        let Some(monitor) = monitor_of(&screens, here) else {
            return;
        };
        let mut places: Places = config::load(&self.paths.places);
        places.places.insert(
            self.widgets[i].instance.id.clone(),
            Place {
                monitor: monitor.name.clone(),
                x: (here.left - monitor.work.left) as f32 / monitor.scale,
                y: (here.top - monitor.work.top) as f32 / monitor.scale,
            },
        );
        if let Err(err) = config::save(&self.paths.places, &places) {
            tracing::warn!("saving widget places: {err}");
        }
        self.seen = self.stamp();
        // Moved to a monitor of another scale, it is sized again.
        let scale = monitor.scale * self.widgets[i].instance.scale;
        if (scale - self.widgets[i].scale).abs() > f32::EPSILON {
            self.place_all();
        } else {
            for j in 0..self.widgets.len() {
                self.share(j, &screens);
            }
        }
    }

    fn act(&mut self, event: Event) {
        match event {
            Event::Click(window, x, y) => {
                if let Some(i) = self.find(window) {
                    self.click(i, x, y);
                }
            }
            Event::Moved(window) => {
                if let Some(i) = self.find(window) {
                    self.moved(i);
                }
            }
            Event::Hover(window, x, y) => {
                if let Some(i) = self.find(window) {
                    let hovered = self.button_at(i, x, y).map(|(index, _)| index);
                    if self.widgets[i].state.hovered != hovered {
                        self.widgets[i].state.hovered = hovered;
                        self.widgets[i].drawn = None;
                        self.draw_due();
                    }
                }
            }
            Event::Leave(window) => {
                if let Some(i) = self.find(window)
                    && self.widgets[i].state.hovered.take().is_some()
                {
                    self.widgets[i].drawn = None;
                    self.draw_due();
                }
            }
            Event::Redraw(window) => {
                if let Some(i) = self.find(window) {
                    self.widgets[i].drawn = None;
                    self.draw_due();
                }
            }
            Event::Displays => self.place_all(),
            // Explorer makes its desktop a little after it announces the taskbar.
            Event::Shell => self.rebuild = Some(Instant::now() + Duration::from_secs(3)),
            // Handled before the host is borrowed, as the menu runs its own loop.
            Event::Menu(_) => {}
        }
    }
}

/// What a widget would show now, so that it is drawn only when that changes.
fn signature(widget: &Widget, values: &Values) -> u64 {
    signature_of(widget, values, 0..widget.entry.widget.elements.len())
}

/// The first element that moves with the sound.
fn first_loud(widget: &crate::format::Widget) -> Option<usize> {
    widget.elements.iter().position(|e| {
        matches!(e.kind, Kind::Spectrum { .. })
            || bind::templates(e).iter().any(|t| t.contains("{audio."))
            || e.visible.as_ref().is_some_and(|c| c.contains("{audio."))
    })
}

fn signature_of(widget: &Widget, values: &Values, part: std::ops::Range<usize>) -> u64 {
    let mut hash = DefaultHasher::new();
    widget.state.month_offset.hash(&mut hash);
    widget.state.hovered.hash(&mut hash);
    widget.scale.to_bits().hash(&mut hash);
    for element in &widget.entry.widget.elements[part] {
        // What is hidden changes nothing until it shows.
        let shown = element
            .visible
            .as_ref()
            .is_none_or(|condition| bind::holds(condition, values));
        shown.hash(&mut hash);
        if !shown {
            continue;
        }
        let gauge_value = match &element.kind {
            Kind::Ring { value, .. } | Kind::Bar { value, .. } => Some(value.as_str()),
            _ => None,
        };
        for template in bind::templates(element) {
            // A gauge's value is taken below.
            let moves = element.rotate.as_deref() == Some(template)
                || element.shift.iter().flatten().any(|by| by == template);
            if template.contains('{') && Some(template) != gauge_value && !moves {
                bind::text(template, values).hash(&mut hash);
            }
        }
        // What is drawn from numbers, finer than they are written.
        match &element.kind {
            // To the pixel: a song's progress creeps far more finely than can be seen.
            Kind::Bar {
                value,
                max,
                vertical,
                ..
            } => {
                let length = if *vertical { element.h } else { element.w } * widget.scale;
                gauge(value, *max, length, values).hash(&mut hash);
            }
            Kind::Ring {
                value, max, sweep, ..
            } => {
                let around = element.w.min(element.h) * widget.scale * std::f32::consts::PI;
                gauge(value, *max, around * *sweep / 360.0, values).hash(&mut hash);
            }
            Kind::Graph { source, .. } => {
                if let Some(history) = values.history(source) {
                    for v in history {
                        v.to_bits().hash(&mut hash);
                    }
                }
            }
            Kind::Spectrum { .. } => {
                // In steps finer than a pixel of any widget.
                for v in &values.spectrum {
                    ((v * 200.0) as i32).hash(&mut hash);
                }
            }
            Kind::Image { source, .. } if source.trim() == "{media.cover}" => {
                values
                    .cover
                    .as_ref()
                    .map(|c| std::sync::Arc::as_ptr(c) as usize)
                    .hash(&mut hash);
            }
            Kind::Calendar { .. } => {
                (values.clock.year, values.clock.month, values.clock.day).hash(&mut hash);
            }
            Kind::Button { .. } => {
                bind::holds("{media.playing}", values).hash(&mut hash);
            }
            _ => {}
        }
        if let Some(behind) = values
            .backdrop
            .as_ref()
            .filter(|_| bind::has_glass(element))
        {
            behind.scene.id.hash(&mut hash);
            // Half a pixel of the small picture is several on the screen, blurred.
            behind
                .at
                .map(|at| (at * 2.0).round() as i32)
                .hash(&mut hash);
        }
        // To half a degree and half a pixel: a minute hand creeps too slowly to follow closer.
        if let Some(rotate) = &element.rotate {
            ((bind::value(rotate, values) * 2.0).round() as i64).hash(&mut hash);
        }
        for by in element.shift.iter().flatten() {
            let pixels = bind::value(by, values) * f64::from(widget.scale);
            ((pixels * 2.0).round() as i64).hash(&mut hash);
        }
    }
    hash.finish()
}

/// How many pixels of a gauge `length` long are filled.
fn gauge(value: &str, max: f32, length: f32, values: &Values) -> u32 {
    let share = (bind::value(value, values) as f32 / max.max(f32::EPSILON)).clamp(0.0, 1.0);
    (share * length).round() as u32
}

/// Where a point of an element is drawn, given how it is turned and moved; `back` goes from what
/// is seen to the element.
fn turned(
    e: &crate::format::Element,
    (x, y): (f32, f32),
    values: &Values,
    back: bool,
) -> (f32, f32) {
    let [px, py] = e.pivot.unwrap_or([e.x + e.w / 2.0, e.y + e.h / 2.0]);
    let angle = e
        .rotate
        .as_ref()
        .map_or(0.0, |a| bind::value(a, values) as f32)
        .to_radians();
    let [mx, my] = e.shift.as_ref().map_or([0.0; 2], |by| {
        [&by[0], &by[1]].map(|v| bind::value(v, values) as f32)
    });
    let around = |x: f32, y: f32, angle: f32| {
        let (sin, cos) = angle.sin_cos();
        let (dx, dy) = (x - px, y - py);
        (px + dx * cos - dy * sin, py + dx * sin + dy * cos)
    };
    if back {
        around(x - mx, y - my, -angle)
    } else {
        let (x, y) = around(x, y, angle);
        (x + mx, y + my)
    }
}

/// The buttons that are shown, in the window's pixels.
fn buttons(widget: &Widget, values: &Values) -> Vec<Area> {
    widget
        .entry
        .widget
        .elements
        .iter()
        .filter(|e| matches!(e.kind, Kind::Button { .. }))
        .filter(|e| e.visible.as_ref().is_none_or(|c| bind::holds(c, values)))
        .map(|e| {
            let corners = [
                (e.x, e.y),
                (e.x + e.w, e.y),
                (e.x, e.y + e.h),
                (e.x + e.w, e.y + e.h),
            ]
            .map(|corner| turned(e, corner, values, false));
            let of = |pick: fn(&(f32, f32)) -> f32| {
                let all = corners.iter().map(pick);
                (
                    all.clone().fold(f32::MAX, f32::min),
                    all.fold(f32::MIN, f32::max),
                )
            };
            let ((left, right), (top, bottom)) = (of(|c| c.0), of(|c| c.1));
            Area {
                left: (left * widget.scale) as i32,
                top: (top * widget.scale) as i32,
                right: (right * widget.scale).ceil() as i32,
                bottom: (bottom * widget.scale).ceil() as i32,
            }
        })
        .collect()
}

fn destroy(window: HWND) {
    SHARED.with_borrow_mut(|shared| shared.remove(&key(window)));
    // SAFETY: destroying this thread's own window.
    unsafe {
        let _ = DestroyWindow(window);
    }
}

/// Acts on the events the procedures recorded, outside of them.
fn drain() {
    loop {
        let Some(event) =
            EVENTS.with_borrow_mut(|events| (!events.is_empty()).then(|| events.remove(0)))
        else {
            return;
        };
        if let Event::Menu(window) = event {
            let opened = HOST.with_borrow(|host| {
                let host = host.as_ref()?;
                let i = host.find(window)?;
                Some((
                    host.controller,
                    host.widgets[i].instance.clone(),
                    host.language.clone(),
                ))
            });
            let Some((owner, instance, language)) = opened else {
                continue;
            };
            let chosen = choose(owner, &instance, &language);
            if chosen == MENU_OPEN {
                open_app();
                continue;
            }
            HOST.with_borrow_mut(|host| {
                let Some(host) = host.as_mut() else { return };
                let Some(i) = host.find(window) else { return };
                match chosen {
                    MENU_LOCK => host.change(i, |x| x.locked = !x.locked),
                    MENU_TOP => host.change(i, |x| x.topmost = !x.topmost),
                    MENU_REMOVE => host.remove(i),
                    size if size > MENU_SIZE => {
                        host.change(i, |x| x.scale = (size - MENU_SIZE) as f32 / 100.0)
                    }
                    _ => {}
                }
            });
            continue;
        }
        HOST.with(|host| {
            if let Ok(mut host) = host.try_borrow_mut()
                && let Some(host) = host.as_mut()
            {
                host.act(event);
            }
        });
    }
}

unsafe extern "system" fn controller_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_TIMER => {
            HOST.with(|host| {
                // Busy when a menu or a drag runs inside the host's own call.
                if let Ok(mut host) = host.try_borrow_mut()
                    && let Some(host) = host.as_mut()
                {
                    host.tick();
                }
            });
            drain();
        }
        WM_EVENTS => drain(),
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            post(Event::Displays);
            wake(window);
        }
        message if message == TASKBAR_CREATED.get() => {
            post(Event::Shell);
            wake(window);
        }
        // SAFETY: the default handling of the message Windows sent.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}

/// The client point a mouse message carries.
fn point(lparam: LPARAM) -> (i32, i32) {
    (
        i32::from(lparam.0 as i16),
        i32::from((lparam.0 >> 16) as i16),
    )
}

unsafe extern "system" fn widget_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let notify = |event: Event| {
        post(event);
        if let Some(controller) = controller() {
            wake(controller);
        }
    };
    match message {
        WM_NCHITTEST => {
            let (x, y) = point(lparam);
            let mut at = POINT { x, y };
            // SAFETY: converting a screen point for this window.
            unsafe {
                let _ = ScreenToClient(window, &mut at);
            }
            let drags = SHARED.with_borrow(|shared| {
                shared.get(&key(window)).is_some_and(|s| {
                    !s.locked
                        && !s.buttons.iter().any(|b| {
                            at.x >= b.left && at.x < b.right && at.y >= b.top && at.y < b.bottom
                        })
                })
            });
            return LRESULT(if drags { HTCAPTION } else { HTCLIENT } as isize);
        }
        WM_LBUTTONUP => {
            let (x, y) = point(lparam);
            notify(Event::Click(key(window), x, y));
        }
        WM_RBUTTONUP | WM_NCRBUTTONUP => notify(Event::Menu(key(window))),
        WM_MOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: window,
                dwHoverTime: 0,
            };
            // SAFETY: asks for `WM_MOUSELEAVE` on this window.
            unsafe {
                let _ = TrackMouseEvent(&mut track);
            }
            let (x, y) = point(lparam);
            notify(Event::Hover(key(window), x, y));
        }
        WM_MOUSE_LEFT => notify(Event::Leave(key(window))),
        WM_ENTERSIZEMOVE => {
            let mut pointer = POINT::default();
            // SAFETY: an out parameter.
            unsafe {
                let _ = GetCursorPos(&mut pointer);
            }
            let here = window_area(window);
            GRAB.set((pointer.x - here.left, pointer.y - here.top));
        }
        WM_MOVING => {
            let mut pointer = POINT::default();
            // SAFETY: for `WM_MOVING` the parameter points to the rectangle being dragged.
            let rect = unsafe {
                let _ = GetCursorPos(&mut pointer);
                &mut *(lparam.0 as *mut RECT)
            };
            SHARED.with_borrow(|shared| {
                if let Some(s) = shared.get(&key(window))
                    && let Some(work) = s.work
                {
                    // From the pointer, not from the last snapped rectangle, or a widget
                    // dragged slowly would never leave the edge it snapped to.
                    let (x, y) = GRAB.get();
                    let (left, top) = (pointer.x - x, pointer.y - y);
                    let wanted = Area {
                        left,
                        top,
                        right: left + rect.right - rect.left,
                        bottom: top + rect.bottom - rect.top,
                    };
                    let to = placement::snap(wanted, work, &s.others, s.within);
                    *rect = RECT {
                        left: to.left,
                        top: to.top,
                        right: to.right,
                        bottom: to.bottom,
                    };
                }
            });
            return LRESULT(1);
        }
        WM_EXITSIZEMOVE => notify(Event::Moved(key(window))),
        // Stays beneath every program's window, unless it is meant to be on top.
        WM_WINDOWPOSCHANGING => {
            // SAFETY: for this message the parameter points to the change about to be made.
            unsafe {
                let change = &mut *(lparam.0 as *mut WINDOWPOS);
                if GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0 {
                    change.hwndInsertAfter = HWND_BOTTOM;
                    change.flags &= !SWP_NOZORDER;
                }
            }
        }
        WM_DPICHANGED => notify(Event::Redraw(key(window))),
        // SAFETY: the default handling of the message Windows sent.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}

fn register(class: PCWSTR, procedure: WNDPROC) -> windows::core::Result<()> {
    // SAFETY: a class of this process with a procedure that lives as long as it.
    unsafe {
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: procedure,
            hInstance: module.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
}

/// Held while a host runs, so that only one does.
struct Single(HANDLE);

impl Drop for Single {
    fn drop(&mut self) {
        // SAFETY: the handle was created by `single` and is closed once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

fn single(paths: &Paths) -> Option<Single> {
    // One for each list of widgets: a trial with another folder is not kept out.
    let mut of = DefaultHasher::new();
    paths
        .config
        .to_string_lossy()
        .to_lowercase()
        .replace('/', "\\")
        .hash(&mut of);
    let name = wide(&format!("Local\\frame-rust-widgets-{:x}", of.finish()));
    // SAFETY: creating a named mutex; the last error says whether it was there already.
    unsafe {
        let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
        let guard = Single(handle);
        (GetLastError() != ERROR_ALREADY_EXISTS).then_some(guard)
    }
}

/// Shows the widgets until the process is ended.
///
/// # Errors
/// When the windows or Direct2D cannot be made.
pub fn run(options: Options) -> Result<(), String> {
    let Some(_single) = single(&options.paths) else {
        tracing::info!("widgets are already shown by another process");
        return Ok(());
    };
    // SAFETY: called before any window of this process is made.
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    register(CONTROLLER_CLASS, Some(controller_procedure)).map_err(|e| e.to_string())?;
    register(WIDGET_CLASS, Some(widget_procedure)).map_err(|e| e.to_string())?;
    // A hidden top-level window: it hears of display changes and can own the menu.
    // SAFETY: creating a window of the class registered above.
    let window = unsafe {
        let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CONTROLLER_CLASS,
            w!("frame-rust widgets"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(module.into()),
            None,
        )
        .map_err(|e| e.to_string())?
    };
    CONTROLLER.set(key(window));
    // SAFETY: registers or looks up a system-wide message name.
    TASKBAR_CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    let mut host = Host {
        paths: options.paths,
        language: options.language,
        controller: window,
        renderer: Renderer::new().map_err(|e| e.to_string())?,
        sources: Sources::default(),
        values: Values::default(),
        widgets: Vec::new(),
        scenery: Scenery::default(),
        seen: [None; 3],
        rebuild: None,
        checked: Instant::now(),
        interval: 0,
        deadline: options
            .max_seconds
            .map(|s| Instant::now() + Duration::from_secs(s)),
    };
    host.values.names = names(&host.language);
    host.values.language.clone_from(&host.language);
    host.reload();
    host.check_covered();
    HOST.with_borrow_mut(|slot| *slot = Some(host));
    // SAFETY: the timer and the message loop of this thread.
    unsafe {
        SetTimer(Some(window), TIMER, TICK, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    HOST.with_borrow_mut(|slot| {
        if let Some(host) = slot.take() {
            for widget in host.widgets {
                destroy(widget.window);
            }
        }
    });
    Ok(())
}
