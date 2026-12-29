//! Fading from the previous wallpaper (#181): the new worker shows the picture of the old one in
//! its windows, and lets it dissolve once its own first frame is there.

#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::time::{Duration, Instant};

use frame_desktop_host::DesktopHost;

/// The argument that names the folder with the pictures.
pub(crate) const FADE_FROM: &str = "--fade-from";

#[cfg(windows)]
const FADE: Duration = Duration::from_millis(700);

#[cfg(windows)]
pub(crate) struct Transition {
    stills: Vec<frame_render::still_frame::StillFrame>,
    ends: Option<Instant>,
}

#[cfg(windows)]
impl Transition {
    pub(crate) fn active(&self) -> bool {
        !self.stills.is_empty()
    }

    /// Puts the old picture into every window of `host` that has one.
    pub(crate) fn show(args: &[String], host: &DesktopHost) -> Self {
        use frame_desktop_host::transition::WindowPicture;
        use frame_render::still_frame::{Picture, StillFrame};

        let mut stills = Vec::new();
        if let Some(dir) = crate::parse_str_flag(args, FADE_FROM).map(PathBuf::from) {
            for win in host.windows() {
                let bounds = win.monitor().bounds;
                let Some(old) = WindowPicture::take(&dir, &win.monitor().device_name)
                    .filter(|p| (p.width, p.height) == (bounds.width(), bounds.height()))
                else {
                    continue;
                };
                let picture = Picture {
                    width: old.width,
                    height: old.height,
                    bgra: old.bgra,
                };
                match StillFrame::show(win.hwnd_isize(), &picture) {
                    Ok(still) => stills.push(still),
                    Err(err) => eprintln!("Could not show the previous wallpaper: {err}"),
                }
            }
        }
        // With the old picture on them, the windows can be in view while the wallpaper loads.
        if !stills.is_empty() {
            host.reveal_windows();
        }
        Self { stills, ends: None }
    }

    /// The new wallpaper is on screen underneath: start the fade.
    pub(crate) fn begin(&mut self) {
        if self.stills.is_empty() || self.ends.is_some() {
            return;
        }
        for still in &self.stills {
            if let Err(err) = still.fade_out(FADE.as_secs_f32()) {
                eprintln!("Could not fade the previous wallpaper: {err}");
            }
        }
        self.ends = Some(Instant::now() + FADE);
    }

    /// Takes the pictures away once they are invisible.
    pub(crate) fn tick(&mut self) {
        if self.ends.is_some_and(|at| Instant::now() >= at) {
            self.stills.clear();
            self.ends = None;
        }
    }
}

/// Wayland and X11 have no window to lay the picture over.
#[cfg(not(windows))]
pub(crate) struct Transition;

#[cfg(not(windows))]
impl Transition {
    pub(crate) fn show(_args: &[String], _host: &DesktopHost) -> Self {
        Self
    }

    pub(crate) fn begin(&mut self) {}

    pub(crate) fn tick(&mut self) {}
}
