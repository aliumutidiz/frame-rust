//! The shell shows a still while sliding virtual desktops. Blend from the
//! same still to the current video frame without seeking or pausing playback.

use frame_desktop_host::DesktopHost;
use frame_desktop_host::desktop_picture::{DesktopChanges, transition_picture};
use frame_render::still_frame::{Picture, StillFrame};
use std::time::{Duration, Instant};

pub(super) struct SwitchFade {
    changes: DesktopChanges,
    overlay: Option<(StillFrame, Instant)>,
}
impl SwitchFade {
    pub fn watch() -> Option<Self> {
        Some(Self {
            changes: DesktopChanges::watch()?,
            overlay: None,
        })
    }
    pub fn wait(&mut self, host: &DesktopHost, changing_wallpaper: bool) -> bool {
        // Windows may stop the composition animation clock while Task View
        // owns the window. Advance by wall time only for the short dissolve.
        let timeout = self.overlay.as_ref().map_or(500, |(_, start)| {
            HOLD.saturating_sub(start.elapsed())
                .as_millis()
                .clamp(16, 500) as u32
        });
        let Some(changed) = self.changes.wait(timeout) else {
            return false;
        };
        if changed {
            self.overlay = None;
        } else if let Some((picture, start)) = self.overlay.as_ref() {
            let opacity = opacity_at(start.elapsed());
            if opacity == 0.0 || (opacity < 1.0 && picture.set_opacity(opacity).is_err()) {
                self.overlay = None;
            }
        }
        if changed && !changing_wallpaper {
            self.overlay = show(host);
        }
        true
    }
}
// A switch takes about 350 ms after the shell announces the new desktop.
// Include decode time in that budget. Avoid showing a late frame over video.
const HOLD: Duration = Duration::from_millis(340);
const FADE: Duration = Duration::from_millis(280);

fn show(host: &DesktopHost) -> Option<(StillFrame, Instant)> {
    let start = Instant::now();
    let [window] = host.windows() else {
        return None;
    };
    let bounds = window.monitor().bounds;
    let path = transition_picture()?;
    let (width, height) = image::image_dimensions(&path).ok()?;
    if (width, height) != (bounds.width(), bounds.height()) {
        return None;
    }
    let mut bgra = image::open(path).ok()?.into_rgba8().into_raw();
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }
    // A slow decode must not flash the still over an already visible video.
    if start.elapsed() >= Duration::from_millis(200) {
        return None;
    }
    let overlay = StillFrame::show(
        window.hwnd_isize(),
        &Picture {
            width,
            height,
            bgra,
        },
    )
    .ok()?;
    Some((overlay, start))
}

fn opacity_at(elapsed: Duration) -> f32 {
    let t = (elapsed.saturating_sub(HOLD).as_secs_f32() / FADE.as_secs_f32()).min(1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

#[test]
fn switch_opacity_holds_then_falls_without_reversing() {
    assert_eq!(opacity_at(Duration::ZERO), 1.0);
    assert_eq!(opacity_at(HOLD), 1.0);
    assert_eq!(opacity_at(HOLD + FADE / 2), 0.5);
    assert_eq!(opacity_at(HOLD + FADE), 0.0);
    let mut previous = 1.0;
    for ms in 0..1000 {
        let opacity = opacity_at(Duration::from_millis(ms));
        assert!(opacity >= 0.0 && opacity <= previous);
        previous = opacity;
    }
}
