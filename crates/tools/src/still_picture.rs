//! Still picture wallpapers without a web view.

use std::path::{Path, PathBuf};

use frame_desktop_host::WallpaperWindow;
use frame_render::still_frame::StillFrame;
use frame_render::still_picture::{PictureFit, PictureLayout, compose, load};
use frame_video::VideoScaleMode;

/// How to show the picture, the same on every monitor.
pub(crate) struct StillPictureOptions {
    pub path: PathBuf,
    pub fit: PictureFit,
    pub position: (f32, f32),
    pub flip: (bool, bool),
}

impl StillPictureOptions {
    pub(crate) fn new(
        path: &Path,
        scale: VideoScaleMode,
        display: &frame_scene::WallpaperDisplayOverride,
    ) -> Self {
        Self {
            path: path.to_path_buf(),
            fit: match scale {
                VideoScaleMode::Fill => PictureFit::Cover,
                VideoScaleMode::Fit => PictureFit::Contain,
                VideoScaleMode::Stretch => PictureFit::Stretch,
                VideoScaleMode::Center => PictureFit::Center,
            },
            position: (display.position_x, display.position_y),
            flip: (display.flip_x, display.flip_y),
        }
    }

    fn layout(&self, win: &WallpaperWindow) -> PictureLayout {
        let monitor = win.monitor();
        PictureLayout {
            width: monitor.bounds.width(),
            height: monitor.bounds.height(),
            fit: self.fit,
            position: self.position,
            flip: self.flip,
            scale_factor: monitor.dpi_x as f32 / 96.0,
        }
    }
}

/// The picture in one window.
pub(crate) struct StillPicture {
    frame: Option<StillFrame>,
    layout: PictureLayout,
}

impl StillPicture {
    /// Shows the picture in `win`. `None` when only a web view can show it.
    pub(crate) fn show(options: &StillPictureOptions, win: &WallpaperWindow) -> Option<Self> {
        let layout = options.layout(win);
        let picture = compose(&load(&options.path)?, &layout);
        match StillFrame::show(win.hwnd_isize(), &picture) {
            Ok(frame) => Some(Self {
                frame: Some(frame),
                layout,
            }),
            Err(err) => {
                eprintln!("Could not show the picture without a web view: {err}");
                None
            }
        }
    }

    /// Draws the picture again if the monitor changed or Windows lost it.
    pub(crate) fn refresh(&mut self, options: &StillPictureOptions, win: &WallpaperWindow) {
        let lost = self.frame.as_ref().is_none_or(StillFrame::is_lost);
        if !lost && self.layout == options.layout(win) {
            return;
        }
        // The file may be gone by now; then the old picture is better than none.
        let Some(source) = load(&options.path) else {
            return;
        };
        self.layout = options.layout(win);
        let picture = compose(&source, &self.layout);
        // A window has room for one.
        self.frame = None;
        match StillFrame::show(win.hwnd_isize(), &picture) {
            Ok(frame) => self.frame = Some(frame),
            Err(err) => eprintln!("Could not draw the picture again: {err}"),
        }
    }
}
