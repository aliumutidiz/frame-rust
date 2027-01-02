//! The panel of the tray icon on Windows: what it shows, and what its buttons do.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use frame_scene::normalize_wallpaper_key;
use frame_widgets::win::gpu::ProcessGpu;

use super::{UiApp, filled_playlists};
use crate::i18n::tr_or;
use crate::ipc::UiRequest;
use crate::tray_panel::{PanelAction, PanelEntry, PanelModel, PanelWords, TrayPanel};

/// Files that can be shown as a picture; previews may be videos too.
const STILL_PREVIEWS: [&str; 6] = ["jpg", "jpeg", "png", "gif", "webp", "bmp"];

/// How often the processor, graphics and memory use is read while the panel is open.
const USAGE_EVERY: Duration = Duration::from_secs(1);

/// Longest side of the picture taken of the running wallpaper, in pixels.
const FRAME_SIDE: u32 = 960;

/// After a change of the wallpaper, until the new one can be taken a picture of.
const SETTLE: Duration = Duration::from_millis(1500);

struct Open {
    panel: TrayPanel,
    /// Since when a wallpaper is shown that there is no picture of yet.
    waits_since: Option<Instant>,
    shown: Option<PathBuf>,
    /// Wallpapers and playlists behind the entries, in their order.
    recents: Vec<PathBuf>,
    playlists: Vec<String>,
    read_at: Instant,
    cpu_time: Duration,
    cpu: Option<f32>,
    memory: Option<f32>,
    graphics: ProcessGpu,
    gpu: Option<f32>,
    gpu_memory: Option<f32>,
}

/// App-side state of the panel.
#[derive(Default)]
pub(super) struct TrayMenu {
    open: Option<Open>,
}

impl TrayMenu {
    pub(super) const fn is_open(&self) -> bool {
        self.open.is_some()
    }
}

impl UiApp {
    /// Opens, serves and closes the panel; called on every round of the event loop.
    pub(super) fn tend_tray_panel(&mut self) {
        if self
            .tray
            .as_ref()
            .is_some_and(|tray| tray.take_panel_request())
        {
            self.open_tray_panel();
        }
        let Some(open) = &self.tray_menu.open else {
            return;
        };
        let actions = open.panel.take_actions();
        let closed = open.panel.is_closed();
        let (recents, playlists) = (open.recents.clone(), open.playlists.clone());
        let acted = !actions.is_empty();
        if closed {
            self.tray_menu.open = None;
        }
        for action in actions {
            self.do_panel_action(action, &recents, &playlists);
        }
        if closed {
            // Fonts and pictures of the panel do not have to stay in memory.
            if self.session.is_none() {
                super::trim_process_working_set();
            }
            return;
        }
        let read = self.read_usage();
        if acted || read {
            self.refresh_tray_panel();
        }
    }

    fn open_tray_panel(&mut self) {
        let Some(tray) = &self.tray else {
            return;
        };
        let (mut model, recents, playlists) = self.panel_model();
        model.memory = self.supervisor.worker_memory_mb();
        let memory = model.memory;
        let workers = self.supervisor.worker_handles();
        let graphics = ProcessGpu::new(&workers);
        model.gpu_memory = graphics.memory_mb(&workers);
        let gpu_memory = model.gpu_memory;
        // One that is still open is closed first.
        self.tray_menu.open = None;
        let frame = self.running_frame();
        let shown = self.supervisor.active_path().map(Path::to_path_buf);
        let waits_since = (shown.is_some() && frame.is_none()).then(Instant::now);
        match TrayPanel::open(model, frame, tray.icon_area()) {
            Ok(panel) => {
                self.tray_menu.open = Some(Open {
                    panel,
                    waits_since,
                    shown,
                    recents,
                    playlists,
                    read_at: Instant::now(),
                    cpu_time: self.supervisor.worker_cpu_time(),
                    cpu: None,
                    memory,
                    graphics,
                    gpu: None,
                    gpu_memory,
                });
            }
            Err(err) => {
                tracing::warn!("could not open the tray panel, showing the menu: {err}");
                tray.open_menu();
            }
        }
    }

    /// Reads the processor, graphics and memory use when it is time to; returns whether it did.
    fn read_usage(&mut self) -> bool {
        let Some(open) = &mut self.tray_menu.open else {
            return false;
        };
        let passed = open.read_at.elapsed();
        if passed < USAGE_EVERY {
            return false;
        }
        let used = self.supervisor.worker_cpu_time();
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        // A worker that ended takes its time with it.
        open.cpu = used
            .checked_sub(open.cpu_time)
            .map(|spent| spent.as_secs_f32() / passed.as_secs_f32() / cores as f32 * 100.0);
        open.memory = self.supervisor.worker_memory_mb();
        let workers = self.supervisor.worker_handles();
        open.gpu = open.graphics.sample(&workers);
        open.gpu_memory = open.graphics.memory_mb(&workers);
        open.cpu_time = used;
        open.read_at = Instant::now();
        true
    }

    fn refresh_tray_panel(&mut self) {
        let (mut model, recents, playlists) = self.panel_model();
        if let Some(open) = &mut self.tray_menu.open {
            (model.cpu, model.memory) = (open.cpu, open.memory);
            (model.gpu, model.gpu_memory) = (open.gpu, open.gpu_memory);
            (open.recents, open.playlists) = (recents, playlists);
            open.panel.update(model);
        }
        self.renew_frame();
    }

    /// Takes a picture of a wallpaper that has come since the panel was opened.
    fn renew_frame(&mut self) {
        let active = self.supervisor.active_path().map(Path::to_path_buf);
        let Some(open) = &mut self.tray_menu.open else {
            return;
        };
        if open.shown != active {
            open.waits_since = active.is_some().then(Instant::now);
            open.shown = active;
        }
        let ready = open
            .waits_since
            .is_some_and(|since| since.elapsed() >= SETTLE);
        // While one wallpaper gives way to another, the picture could be of either.
        if !ready || self.supervisor.has_retiring() || self.supervisor.has_pending_ready() {
            return;
        }
        if let Some(frame) = self.running_frame()
            && let Some(open) = &mut self.tray_menu.open
        {
            open.waits_since = None;
            open.panel.show_frame(frame);
        }
    }

    /// What the wallpaper on the default display shows now; `None` when it gives nothing away.
    fn running_frame(&self) -> Option<image::DynamicImage> {
        use frame_desktop_host::transition::small_pictures_of;
        let mut pictures: Vec<_> = self
            .supervisor
            .worker_ids()
            .into_iter()
            .flat_map(|pid| small_pictures_of(pid, FRAME_SIDE))
            .collect();
        let wanted = self.settings.resolved_default_monitor();
        pictures.sort_by_key(|p| p.monitor != wanted);
        let mut picture = pictures.into_iter().next()?;
        let mut lit = false;
        for pixel in picture.bgra.as_chunks_mut::<4>().0 {
            lit |= pixel[..3].iter().any(|c| *c > 6);
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        // Nothing drawn yet, or a window that does not give its contents away.
        if !lit {
            return None;
        }
        image::RgbaImage::from_raw(picture.width, picture.height, picture.bgra).map(Into::into)
    }

    /// What the panel shows now, with the wallpapers and playlists behind its entries.
    fn panel_model(&self) -> (PanelModel, Vec<PathBuf>, Vec<String>) {
        let language = self.settings.language.as_str();
        let word = |key, english| tr_or(language, key, english).to_string();
        let active = self.supervisor.active_path();
        let recents = self.recent_wallpapers();
        let speed = active
            .and_then(|path| {
                let key = normalize_wallpaper_key(path);
                self.library.iter().find(|w| w.norm_key == key)
            })
            .filter(|w| matches!(w.wallpaper_type.as_str(), "Video" | "Scene"))
            .and(active)
            .map(|path| self.settings.display_override_for_path(path).playback_speed);
        let playing = self.settings.active_playlist_id.as_deref();
        let model = PanelModel {
            words: PanelWords {
                open: word("tray.openUi", "Open frame-rust"),
                speed: word("inspector.playbackSpeed", "Playback speed"),
                recents: word("tray.recents", "Recent Wallpapers"),
                playlists: word("ctx.playlists", "Playlists"),
                exit: word("tray.exit", "Exit"),
            },
            rtl: matches!(language, "ar" | "fa"),
            title: active.map_or_else(
                || word("status.noWallpaper", "No Wallpaper"),
                |path| self.title_or_name(path),
            ),
            playing: active.is_some(),
            picture: active.and_then(|path| self.still_picture(path)),
            paused: self.supervisor.is_paused(),
            muted: self.settings.muted,
            speed,
            recents: recents
                .iter()
                .map(|path| PanelEntry {
                    title: self.title_or_name(path),
                    picture: self.still_picture(path),
                })
                .collect(),
            playlists: filled_playlists(&self.settings)
                .map(|p| (p.name.clone(), playing == Some(p.id.as_str())))
                .collect(),
            cpu: None,
            memory: None,
            gpu: None,
            gpu_memory: None,
        };
        let playlists = filled_playlists(&self.settings)
            .map(|p| p.id.clone())
            .collect();
        (model, recents, playlists)
    }

    fn still_picture(&self, path: &Path) -> Option<PathBuf> {
        let key = normalize_wallpaper_key(path);
        let item = self.library.iter().find(|w| w.norm_key == key)?;
        self.previews.get(&item.key).filter(|p| is_still_picture(p))
    }

    fn do_panel_action(&mut self, action: PanelAction, recents: &[PathBuf], playlists: &[String]) {
        use frame_desktop_host::TrayCommand;
        match action {
            PanelAction::Reload => self.handle_tray(TrayCommand::Reload),
            PanelAction::TogglePause => self.handle_tray(TrayCommand::TogglePause),
            PanelAction::Next => self.handle_tray(TrayCommand::NextWallpaper),
            PanelAction::ToggleMute => self.handle_tray(TrayCommand::ToggleMute),
            PanelAction::OpenApp => self.handle_tray(TrayCommand::OpenUi),
            PanelAction::Exit => self.handle_tray(TrayCommand::Exit),
            PanelAction::Previous => self.open_recent(recents.first()),
            PanelAction::Recent(i) => self.open_recent(recents.get(i)),
            PanelAction::Playlist(i) => {
                if let Some(id) = playlists.get(i) {
                    self.show_playlist(Some(id.clone()));
                }
            }
            PanelAction::Speed(speed) => self.set_speed(speed),
        }
    }

    /// Sets the speed of the wallpaper on screen, as its page in the window does.
    fn set_speed(&mut self, speed: f32) {
        let Some(path) = self.supervisor.active_path().map(Path::to_path_buf) else {
            return;
        };
        let alignment = self.settings.display_override_for_path(&path).alignment;
        self.handle_ipc(UiRequest::SaveWallpaperDisplay {
            path: path.to_string_lossy().into_owned(),
            alignment,
            also_align: Vec::new(),
            playback_speed: speed,
            saturation: None,
            hue: None,
            brightness: None,
            contrast: None,
            gamma: None,
            flip_x: None,
            flip_y: None,
            position_x: None,
            position_y: None,
            zoom: None,
            stop_after: None,
            apply_now: Some(true),
        });
    }
}

fn is_still_picture(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| STILL_PREVIEWS.contains(&e.to_ascii_lowercase().as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_still_pictures_are_shown() {
        assert!(is_still_picture(Path::new(r"C:\w\preview.JPG")));
        assert!(is_still_picture(Path::new("/w/preview.gif")));
        assert!(!is_still_picture(Path::new("/w/preview.mp4")));
        assert!(!is_still_picture(Path::new("/w/preview")));
    }
}
