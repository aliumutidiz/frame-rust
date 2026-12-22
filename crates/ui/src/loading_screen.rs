//! Loading screen shown on top of the screen saver until the wallpaper has drawn.
//!
//! Each display gets a blurred copy of the wallpaper's preview image, the app logo and three
//! pulsing dots. The window is faded in over the desktop and faded out over the wallpaper, so
//! starting the screen saver never shows a black frame.

use std::path::Path;
use std::time::{Duration, Instant};

use frame_desktop_host::PixelRect;
use image::imageops::{self, FilterType};
use image::{Rgba, RgbaImage};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, ReleaseDC, SetDIBitsToDevice,
};

const FADE_IN: Duration = Duration::from_millis(200);
const FADE_OUT: Duration = Duration::from_millis(450);
/// Shorter loads would make the loading screen look like a flicker.
const MIN_VISIBLE: Duration = Duration::from_millis(900);
/// Video and web workers report ready just before their first frame reaches the screen.
const SETTLE: Duration = Duration::from_millis(700);
/// Stop waiting for a wallpaper that never reports ready.
const GIVE_UP: Duration = Duration::from_secs(20);

const PLAIN_BACKGROUND: Rgba<u8> = Rgba([16, 18, 24, 255]);
/// Preview brightness kept behind the logo, in percent.
const BACKGROUND_BRIGHTNESS: u32 = 45;

/// What the screen saver should do with the loading window right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Show the window at this opacity.
    Visible(u8),
    /// The wallpaper is fully visible; stop animating.
    Finished,
}

/// Decides opacity over time from when the wallpaper became ready.
#[derive(Debug, Default)]
pub struct Timeline {
    ready_at: Option<Duration>,
}

impl Timeline {
    /// Returns the phase at `elapsed` since start. `ready` may be reported repeatedly.
    pub fn advance(&mut self, elapsed: Duration, ready: bool) -> Phase {
        if self.ready_at.is_none() && (ready || elapsed >= GIVE_UP) {
            self.ready_at = Some(elapsed);
        }
        let fade_start = self.ready_at.map(|at| (at + SETTLE).max(MIN_VISIBLE));
        match fade_start {
            Some(start) if elapsed >= start + FADE_OUT => Phase::Finished,
            Some(start) if elapsed >= start => {
                Phase::Visible(255 - fraction(elapsed - start, FADE_OUT))
            }
            _ => Phase::Visible(fraction(elapsed, FADE_IN)),
        }
    }
}

fn fraction(elapsed: Duration, total: Duration) -> u8 {
    (elapsed.as_secs_f32() / total.as_secs_f32() * 255.0).min(255.0) as u8
}

/// Pre-rendered artwork for one display.
struct Pane {
    x: i32,
    y: i32,
    art: RgbaImage,
}

/// Artwork for every display, in the loading window's client coordinates.
pub struct LoadingScreen {
    panes: Vec<Pane>,
    started: Instant,
}

impl LoadingScreen {
    /// Renders the artwork. `displays` are screen rectangles and `origin` is the window's position.
    pub fn new(displays: &[PixelRect], origin: (i32, i32), wallpaper: &Path) -> Self {
        let preview = load_preview(wallpaper);
        let logo = image::load_from_memory(crate::protocol::TRAY_LOGO_PNG)
            .map(|i| i.to_rgba8())
            .ok();
        let panes = displays
            .iter()
            .filter(|d| d.width() > 0 && d.height() > 0)
            .map(|d| Pane {
                x: d.left - origin.0,
                y: d.top - origin.1,
                art: render_art(d.width(), d.height(), preview.as_ref(), logo.as_ref()),
            })
            .collect();
        Self {
            panes,
            started: Instant::now(),
        }
    }

    /// Draws the full artwork once.
    pub fn paint(&self, hwnd: HWND) {
        for pane in &self.panes {
            blit(hwnd, pane.x, pane.y, &pane.art);
        }
        self.paint_dots(hwnd);
    }

    /// Redraws only the animated dots.
    pub fn paint_dots(&self, hwnd: HWND) {
        let t = self.started.elapsed().as_secs_f32();
        for pane in &self.panes {
            let (x, y, dots) = render_dots(&pane.art, t);
            blit(hwnd, pane.x + x as i32, pane.y + y as i32, &dots);
        }
    }
}

fn load_preview(wallpaper: &Path) -> Option<RgbaImage> {
    let file = if wallpaper.is_dir() {
        let project = frame_scene::WallpaperProject::load_from_dir(wallpaper).ok();
        let named = project.as_ref().and_then(|p| p.preview.as_deref());
        frame_scene::resolve_preview_path(wallpaper, named)?
    } else {
        wallpaper.to_path_buf()
    };
    // Reads the format from the content: Workshop previews are often misnamed.
    image::ImageReader::open(file)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()
        .map(|i| i.to_rgba8())
}

fn render_art(
    width: u32,
    height: u32,
    preview: Option<&RgbaImage>,
    logo: Option<&RgbaImage>,
) -> RgbaImage {
    let mut art = match preview {
        Some(img) if img.width() > 0 && img.height() > 0 => blurred_cover(img, width, height),
        _ => RgbaImage::from_pixel(width, height, PLAIN_BACKGROUND),
    };
    if let Some(logo) = logo {
        let size = (height / 10).max(16);
        let logo = imageops::resize(logo, size, size, FilterType::Triangle);
        let x = (i64::from(width) - i64::from(size)) / 2;
        let y = (i64::from(height) - i64::from(size)) / 2 - i64::from(size) / 4;
        imageops::overlay(&mut art, &logo, x, y);
    }
    art
}

/// Crops `img` to the display's shape, blurs it by shrinking it, and darkens it.
fn blurred_cover(img: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    let scale = (img.width() as f32 / width as f32).min(img.height() as f32 / height as f32);
    let crop_w = ((width as f32 * scale) as u32).clamp(1, img.width());
    let crop_h = ((height as f32 * scale) as u32).clamp(1, img.height());
    let crop = imageops::crop_imm(
        img,
        (img.width() - crop_w) / 2,
        (img.height() - crop_h) / 2,
        crop_w,
        crop_h,
    )
    .to_image();
    let small_w = 64;
    let small_h = (small_w * height / width).max(1);
    let mut small = imageops::blur(
        &imageops::resize(&crop, small_w, small_h, FilterType::Triangle),
        1.5,
    );
    for px in small.pixels_mut() {
        for channel in &mut px.0[..3] {
            *channel = (u32::from(*channel) * BACKGROUND_BRIGHTNESS / 100) as u8;
        }
        px.0[3] = 255;
    }
    imageops::resize(&small, width, height, FilterType::CatmullRom)
}

/// Renders the dot strip over its part of `art`; returns its position and pixels.
fn render_dots(art: &RgbaImage, t: f32) -> (u32, u32, RgbaImage) {
    let radius = (art.height() as f32 / 200.0).max(2.0);
    let gap = radius * 5.0;
    let w = ((gap * 2.0 + radius * 4.0) as u32).min(art.width());
    let h = ((radius * 4.0) as u32).min(art.height());
    let x = (art.width() - w) / 2;
    let y = (art.height() / 2 + art.height() / 14).min(art.height() - h);
    let mut strip = imageops::crop_imm(art, x, y, w, h).to_image();
    for (px, py, pixel) in strip.enumerate_pixels_mut() {
        for i in 0..3 {
            let cx = w as f32 / 2.0 + (i as f32 - 1.0) * gap;
            let dist = (px as f32 + 0.5 - cx).hypot(py as f32 + 0.5 - h as f32 / 2.0);
            let coverage = (radius + 0.5 - dist).clamp(0.0, 1.0);
            let pulse = 0.35 + 0.65 * (0.5 + 0.5 * (t * 5.0 - i as f32 * 0.9).sin());
            let a = coverage * pulse;
            for channel in &mut pixel.0[..3] {
                *channel = (f32::from(*channel) * (1.0 - a) + 255.0 * a) as u8;
            }
        }
    }
    (x, y, strip)
}

fn blit(hwnd: HWND, x: i32, y: i32, img: &RgbaImage) {
    let (w, h) = img.dimensions();
    let bgra: Vec<u8> = img
        .pixels()
        .flat_map(|p| [p.0[2], p.0[1], p.0[0], 255])
        .collect();
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            // Negative height means the first row is the top one.
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: `bgra` holds exactly `w * h` 32-bit pixels as described by `info`, and the DC is
    // released on the thread that acquired it.
    unsafe {
        let dc = GetDC(Some(hwnd));
        if dc.0.is_null() {
            return;
        }
        SetDIBitsToDevice(
            dc,
            x,
            y,
            w,
            h,
            0,
            0,
            0,
            h,
            bgra.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
        ReleaseDC(Some(hwnd), dc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    #[test]
    fn fades_in_waits_for_wallpaper_then_fades_out() {
        let mut t = Timeline::default();
        assert_eq!(t.advance(ms(0), false), Phase::Visible(0));
        assert_eq!(t.advance(ms(5000), false), Phase::Visible(255));
        assert_eq!(t.advance(ms(6000), true), Phase::Visible(255));
        // Still opaque while the first frame settles, then fading, then gone.
        assert_eq!(t.advance(ms(6699), true), Phase::Visible(255));
        assert!(matches!(
            t.advance(ms(6925), true),
            Phase::Visible(100..=155)
        ));
        assert_eq!(t.advance(ms(7150), true), Phase::Finished);
    }

    #[test]
    fn fast_and_broken_wallpapers_do_not_flicker_or_hang() {
        let mut fast = Timeline::default();
        assert!(matches!(fast.advance(ms(10), true), Phase::Visible(_)));
        assert_eq!(fast.advance(ms(850), true), Phase::Visible(255));

        let mut broken = Timeline::default();
        assert_eq!(broken.advance(ms(19_999), false), Phase::Visible(255));
        let _ = broken.advance(GIVE_UP, false);
        assert_eq!(broken.advance(ms(22_000), false), Phase::Finished);
    }

    #[test]
    fn artwork_fills_any_display_shape() {
        let preview = RgbaImage::from_pixel(200, 200, Rgba([200, 100, 50, 255]));
        for (w, h) in [(1920, 1080), (1080, 1920), (3440, 1440), (40, 30)] {
            let art = render_art(w, h, Some(&preview), None);
            assert_eq!(art.dimensions(), (w, h));
            let corner = art.get_pixel(0, 0).0;
            assert!(corner[0] > 60 && corner[0] < 120, "darkened: {corner:?}");
            let (x, y, dots) = render_dots(&art, 0.0);
            assert!(x + dots.width() <= w && y + dots.height() <= h);
        }
        assert_eq!(
            *render_art(8, 8, None, None).get_pixel(0, 0),
            PLAIN_BACKGROUND
        );
    }
}
