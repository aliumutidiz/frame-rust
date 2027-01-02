//! Cover art of the playing track: its pixels, and the colors wallpapers take from it.

use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};

use image::DynamicImage;
use image::imageops::FilterType;

/// Longest side kept. Wallpapers show covers small, but some players send 3000 px.
const MAX_SIDE: u32 = 512;

/// Cover of the playing track, decoded once and shared by the layers that show it.
#[derive(Clone)]
pub struct MediaCover {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Rows of RGBA8 pixels, without padding.
    pub rgba: Vec<u8>,
    /// Colors of the image.
    pub colors: CoverColors,
    /// Identifies the image this was decoded from.
    source: u64,
}

impl PartialEq for MediaCover {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl fmt::Debug for MediaCover {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaCover")
            .field("size", &(self.width, self.height))
            .field("colors", &self.colors)
            .finish_non_exhaustive()
    }
}

impl MediaCover {
    /// Decodes the image file (PNG, JPEG, WebP, BMP or GIF) a player gave as cover.
    #[must_use]
    pub fn decode(file: &[u8]) -> Option<Self> {
        Self::decode_from(file, "")
    }

    /// [`Self::decode`] for the picture the player `source_app_id` gave, without what that player
    /// adds around the cover.
    #[must_use]
    pub fn decode_from(file: &[u8], source_app_id: &str) -> Option<Self> {
        let image = without_player_frame(image::load_from_memory(file).ok()?, source_app_id);
        let image = if image.width().max(image.height()) > MAX_SIDE {
            image.resize(MAX_SIDE, MAX_SIDE, FilterType::Triangle)
        } else {
            image
        };
        let image = image.into_rgba8();
        let (width, height) = image.dimensions();
        let mut cover = Self::from_rgba(width, height, image.into_raw())?;
        cover.source = hash(file);
        Some(cover)
    }

    /// Wraps pixels that are already decoded.
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 || rgba.len() != width as usize * height as usize * 4 {
            return None;
        }
        Some(Self {
            colors: CoverColors::of(&rgba),
            source: hash(&rgba),
            width,
            height,
            rgba,
        })
    }

    /// Whether this cover was decoded from `file`.
    #[must_use]
    pub fn is_from(&self, file: &[u8]) -> bool {
        self.source == hash(file)
    }

    /// The largest centered part whose width is `aspect` times its height, as `(width, height,
    /// RGBA8 pixels)`.
    #[must_use]
    pub fn cropped(&self, aspect: f32) -> (u32, u32, Vec<u8>) {
        let (width, height) = (self.width as f32, self.height as f32);
        let side = |ideal: f32, max: u32| (ideal.round() as u32).clamp(1, max);
        let crop_width = side(height * aspect, self.width);
        let crop_height = side(width / aspect, self.height);
        if (crop_width, crop_height) == (self.width, self.height) {
            return (self.width, self.height, self.rgba.clone());
        }
        let left = ((self.width - crop_width) / 2) as usize * 4;
        let top = ((self.height - crop_height) / 2) as usize;
        let pixels = self
            .rgba
            .chunks_exact(self.width as usize * 4)
            .skip(top)
            .take(crop_height as usize)
            .flat_map(|row| &row[left..left + crop_width as usize * 4])
            .copied()
            .collect();
        (crop_width, crop_height, pixels)
    }
}

/// Spotify hands Windows a 300x300 picture: the cover in a 234x234 square at the top, plain margins
/// at its sides and its logo below. Returns the cover alone, at the size it was sent.
///
/// The margins are checked first, so that a version that sends the whole cover is left as it is.
#[must_use]
pub fn without_player_frame(image: DynamicImage, source_app_id: &str) -> DynamicImage {
    const SIZE: u32 = 300;
    const LEFT: u32 = 33;
    const SIDE: u32 = 234;
    if !source_app_id.to_ascii_lowercase().contains("spotify")
        || (image.width(), image.height()) != (SIZE, SIZE)
    {
        return strip_browser_letterbox(image, source_app_id);
    }
    let pixels = image.to_rgba8();
    let margin = *pixels.get_pixel(0, 0);
    // Compression leaves plain areas slightly uneven, and hidden pixels may hold any color.
    let is_margin = |x: u32, y: u32| {
        let pixel = pixels.get_pixel(x, y);
        (pixel[3] < 8 && margin[3] < 8)
            || pixel
                .0
                .iter()
                .zip(margin.0)
                .all(|(a, b)| a.abs_diff(b) <= 8)
    };
    // One column next to the cover is left out, where its edge may be smoothed.
    let framed = (0..SIDE).all(|y| {
        (0..LEFT - 1)
            .chain(LEFT + SIDE + 1..SIZE)
            .all(|x| is_margin(x, y))
    });
    if framed {
        image.crop_imm(LEFT, 0, SIDE, SIDE)
    } else {
        image
    }
}

/// Crops symmetric black letterbox bars added by browsers around landscape video thumbnails so
/// the artwork fills the Now Playing card without wasting area or amplifying blur.
fn strip_browser_letterbox(image: DynamicImage, source_app_id: &str) -> DynamicImage {
    let low = source_app_id.to_ascii_lowercase();
    if !crate::media_types::is_browser_source_id(&low) && low != "browser" {
        return image;
    }
    let (w, h) = (image.width(), image.height());
    // Require landscape input so dark minimalist 1:1 album covers are never trimmed.
    if w < 64 || h < 64 || w * 10 < h * 11 {
        return image;
    }
    let rgba = image.to_rgba8();
    let x_step = (w / 64).max(1) as usize;
    let is_bar_row = |y: u32| {
        (0..w)
            .step_by(x_step)
            .chain(std::iter::once(w - 1))
            .all(|x| {
                let p = rgba.get_pixel(x, y).0;
                p[0] <= 14 && p[1] <= 14 && p[2] <= 14 && p[3] >= 240
            })
    };

    let mut top = 0u32;
    while top < h / 3 && is_bar_row(top) {
        top += 1;
    }
    let mut bot = 0u32;
    while bot < h / 3 && is_bar_row(h - 1 - bot) {
        bot += 1;
    }
    let min_bar = h / 20;
    let sym_tol = (h / 20).max(4);
    let kept_h = h.saturating_sub(top + bot);
    if top < min_bar || bot < min_bar || top.abs_diff(bot) > sym_tol || kept_h < (h * 4) / 10 {
        return image;
    }

    // Avoid cropping solid-black images: require real interior brightness.
    let inner_y_step = (kept_h / 16).max(1) as usize;
    let inner_x_step = (w / 16).max(1) as usize;
    let has_content = (top..top + kept_h)
        .step_by(inner_y_step)
        .chain(std::iter::once(top + kept_h - 1))
        .any(|y| {
            (0..w)
                .step_by(inner_x_step)
                .chain(std::iter::once(w - 1))
                .any(|x| {
                    let p = rgba.get_pixel(x, y).0;
                    p[0].max(p[1]).max(p[2]) >= 28
                })
        });
    if !has_content {
        return image;
    }
    image.crop_imm(0, top, w, kept_h)
}

/// Returns `true` when `file` looks like a browser's own app icon emitted via SMTC before real
/// MediaSession artwork arrives (transparent corners on a square icon, or Chrome's circular logo
/// flattened onto black corners).
#[must_use]
pub fn is_browser_app_icon(file: &[u8], source_app_id: &str) -> bool {
    let low = source_app_id.to_ascii_lowercase();
    if !crate::media_types::is_browser_source_id(&low) && low != "browser" {
        return false;
    }
    let Ok(image) = image::load_from_memory(file) else {
        return false;
    };
    is_browser_app_icon_image(&image, &low)
}

fn is_browser_app_icon_image(image: &DynamicImage, low_src: &str) -> bool {
    let (w, h) = (image.width(), image.height());
    if w < 32 || h < 32 || w.max(h) > 512 || w.abs_diff(h) > 4 {
        return false;
    }
    let rgba = image.to_rgba8();
    let corners = [
        *rgba.get_pixel(1, 1),
        *rgba.get_pixel(w - 2, 1),
        *rgba.get_pixel(1, h - 2),
        *rgba.get_pixel(w - 2, h - 2),
    ];
    // Real square album covers are opaque; browser app icons sit on a transparent padded canvas.
    // Require the outer 2px border to be transparent too so circular artwork touching the edges
    // or square covers with cut-out corners are not falsely rejected.
    if corners.iter().all(|p| p[3] < 32) {
        let outer_transparent = (0..w).all(|x| {
            rgba.get_pixel(x, 0)[3] < 32
                && rgba.get_pixel(x, 1)[3] < 32
                && rgba.get_pixel(x, h - 2)[3] < 32
                && rgba.get_pixel(x, h - 1)[3] < 32
        }) && (0..h).all(|y| {
            rgba.get_pixel(0, y)[3] < 32
                && rgba.get_pixel(1, y)[3] < 32
                && rgba.get_pixel(w - 2, y)[3] < 32
                && rgba.get_pixel(w - 1, y)[3] < 32
        });
        if outer_transparent {
            return true;
        }
    }
    // Guard against Chrome's logo flattened onto pure black corners.
    if (low_src.contains("chrome") || low_src == "browser")
        && corners.iter().all(|p| p[0] <= 8 && p[1] <= 8 && p[2] <= 8)
    {
        let center = rgba.get_pixel(w / 2, h / 2).0;
        let top = rgba.get_pixel(w / 2, h / 6).0;
        let bot_left = rgba.get_pixel(w / 4, (h * 3) / 4).0;
        let right = rgba.get_pixel((w * 4) / 5, h / 2).0;
        let blue_center = center[2] >= 180
            && center[2] > center[0].saturating_add(40)
            && center[2] > center[1].saturating_add(15);
        let red_top = top[0] >= 170
            && top[0] > top[1].saturating_add(60)
            && top[0] > top[2].saturating_add(60);
        let green_bl = bot_left[1] >= 110
            && bot_left[1] > bot_left[0].saturating_add(35)
            && bot_left[1] > bot_left[2].saturating_add(20);
        let yellow_right = right[0] >= 190 && right[1] >= 160 && right[2] <= 110;
        return blue_center && red_top && green_bl && yellow_right;
    }
    false
}

pub(crate) fn hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Colors of a cover, as RGB from 0 to 1. The default, all black, stands for no cover.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CoverColors {
    /// Most prominent color. Gray, black and white areas do not count.
    pub primary: [f32; 3],
    /// Second prominent color, of another hue.
    pub secondary: [f32; 3],
    /// Third prominent color, of a hue unlike the other two.
    pub tertiary: [f32; 3],
    /// Color for text over `primary`: `secondary` or `tertiary` if one contrasts enough with it,
    /// otherwise `high_contrast`.
    pub text: [f32; 3],
    /// White if `primary` is very dark, black otherwise.
    pub high_contrast: [f32; 3],
}

const HUES: usize = 36;
/// Hues at least this many steps apart count as different colors (40 degrees).
const DISTINCT_HUES: usize = 4;
/// Contrast ratio that WCAG asks of normal text.
const READABLE_CONTRAST: f32 = 4.5;

impl CoverColors {
    fn of(rgba: &[u8]) -> Self {
        // Weight and weighted sum of the vivid pixels of every hue.
        let mut hues = [[0.0f32; 4]; HUES];
        let mut sum = [0.0f32; 3];
        let mut count = 0.0f32;
        for &[r, g, b, a] in rgba.as_chunks::<4>().0 {
            if a < 128 {
                continue;
            }
            let rgb = [r, g, b].map(|c| f32::from(c) / 255.0);
            count += 1.0;
            for (sum, c) in sum.iter_mut().zip(rgb) {
                *sum += c;
            }
            let (hue, saturation, value) = hue_saturation_value(rgb);
            if saturation < 0.25 || value < 0.2 {
                continue;
            }
            let weight = saturation * value;
            let bin = &mut hues[(hue * HUES as f32) as usize % HUES];
            bin[0] += weight;
            for (bin, c) in bin[1..].iter_mut().zip(rgb) {
                *bin += c * weight;
            }
        }
        if count == 0.0 {
            return Self::default();
        }

        // The heaviest hue, with its neighbors, away from the ones already taken.
        let next_color = |taken: &[usize]| -> Option<(usize, [f32; 3])> {
            (0..HUES)
                .filter(|&hue| {
                    taken.iter().all(|&other| {
                        let steps = hue.abs_diff(other);
                        steps.min(HUES - steps) >= DISTINCT_HUES
                    })
                })
                .map(|hue| {
                    let mut total = [0.0f32; 4];
                    for near in [hue + HUES - 1, hue, hue + 1] {
                        for (total, part) in total.iter_mut().zip(hues[near % HUES]) {
                            *total += part;
                        }
                    }
                    (hue, total)
                })
                .filter(|(_, total)| total[0] > count * 0.01)
                .max_by(|(_, a), (_, b)| a[0].total_cmp(&b[0]))
                .map(|(hue, [weight, r, g, b])| (hue, [r, g, b].map(|c| c / weight)))
        };
        let (primary, secondary, tertiary) = match next_color(&[]) {
            Some((first, primary)) => match next_color(&[first]) {
                Some((second, secondary)) => {
                    let tertiary = next_color(&[first, second]);
                    let tertiary = tertiary.map_or_else(|| shade(primary, 0.5), |(_, color)| color);
                    (primary, secondary, tertiary)
                }
                None => (primary, shade(primary, 0.5), shade(primary, 0.8)),
            },
            // A cover in black and white.
            None => {
                let average = sum.map(|c| c / count);
                (average, shade(average, 0.5), shade(average, 0.8))
            }
        };

        let [white, black] = [[1.0; 3], [0.0; 3]];
        let high_contrast = if contrast(primary, white) > contrast(primary, black) {
            white
        } else {
            black
        };
        let text = [secondary, tertiary]
            .into_iter()
            .find(|&color| contrast(primary, color) >= READABLE_CONTRAST)
            .unwrap_or(high_contrast);
        Self {
            primary,
            secondary,
            tertiary,
            text,
            high_contrast,
        }
    }
}

/// Moves a dark color towards white and a light one towards black.
fn shade(color: [f32; 3], amount: f32) -> [f32; 3] {
    let goal = if luminance(color) < 0.2 { 1.0 } else { 0.0 };
    color.map(|c| c + (goal - c) * amount)
}

/// Hue, saturation and value, all from 0 to 1.
fn hue_saturation_value([r, g, b]: [f32; 3]) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let range = max - r.min(g).min(b);
    if range <= 0.0 {
        return (0.0, 0.0, max);
    }
    let sixths = if max == r {
        (g - b) / range
    } else if max == g {
        (b - r) / range + 2.0
    } else {
        (r - g) / range + 4.0
    };
    ((sixths / 6.0).rem_euclid(1.0), range / max, max)
}

/// Relative luminance as defined by WCAG.
fn luminance(color: [f32; 3]) -> f32 {
    let [r, g, b] = color.map(|c| {
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Contrast ratio between two colors, from 1 to 21.
fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cover(width: u32, areas: &[([u8; 3], u32)]) -> MediaCover {
        let rgba: Vec<u8> = areas
            .iter()
            .flat_map(|&([r, g, b], rows)| [r, g, b, 255].repeat((rows * width) as usize))
            .collect();
        let height = areas.iter().map(|&(_, rows)| rows).sum();
        MediaCover::from_rgba(width, height, rgba).expect("pixels")
    }

    #[test]
    fn colors_are_the_prominent_hues_and_skip_grays() {
        let [red, blue, green] = [[200, 20, 20], [20, 40, 200], [30, 160, 40]];
        let colors = cover(
            8,
            &[
                ([128, 128, 128], 60),
                ([250, 250, 250], 20),
                (red, 12),
                ([210, 30, 20], 4),
                (blue, 8),
                (green, 4),
            ],
        )
        .colors;
        let is = |color: [f32; 3], expected: [u8; 3]| {
            (0..3).all(|i| (color[i] * 255.0 - f32::from(expected[i])).abs() < 12.0)
        };
        assert!(is(colors.primary, red), "{colors:?}");
        assert!(is(colors.secondary, blue), "{colors:?}");
        assert!(is(colors.tertiary, green), "{colors:?}");
        // Neither blue nor green can be read over this red.
        assert_eq!(colors.high_contrast, [1.0; 3]);
        assert_eq!(colors.text, [1.0; 3]);
    }

    #[test]
    fn text_uses_a_color_of_the_cover_that_contrasts() {
        let yellow = cover(4, &[([250, 220, 60], 10), ([30, 20, 120], 4)]).colors;
        assert_eq!(yellow.text, yellow.secondary);
        assert_eq!(yellow.high_contrast, [0.0; 3]);
        assert!(contrast(yellow.primary, yellow.text) >= READABLE_CONTRAST);
    }

    #[test]
    fn covers_without_color_still_give_readable_text() {
        for gray in [0, 40, 128, 255] {
            let colors = cover(4, &[([gray; 3], 4)]).colors;
            assert!(
                contrast(colors.primary, colors.text) >= READABLE_CONTRAST,
                "{gray}: {colors:?}"
            );
        }
    }

    #[test]
    fn decodes_files_and_tells_them_apart() {
        let encode = |color: [u8; 3]| {
            let image = image::RgbImage::from_pixel(1024, 512, image::Rgb(color));
            let mut file = std::io::Cursor::new(Vec::new());
            image
                .write_to(&mut file, image::ImageFormat::Png)
                .expect("encode");
            file.into_inner()
        };
        let (red, blue) = (encode([255, 0, 0]), encode([0, 0, 255]));
        let cover = MediaCover::decode(&red).expect("decode");
        assert_eq!((cover.width, cover.height), (512, 256));
        assert!(cover.is_from(&red) && !cover.is_from(&blue));
        assert_eq!(cover, MediaCover::decode(&red).expect("decode"));
        assert_ne!(cover, MediaCover::decode(&blue).expect("decode"));
        assert!(MediaCover::decode(b"not an image").is_none());
    }

    #[test]
    fn takes_the_frame_off_what_spotify_sends() {
        // The layout Spotify uses: cover, plain margins, logo below.
        let framed = |margin: [u8; 4]| {
            image::RgbaImage::from_fn(300, 300, |x, y| {
                image::Rgba(match (x, y) {
                    (33..267, 0..234) => [x as u8, y as u8, 90, 255],
                    (90..210, 250..285) => [30, 215, 96, 255],
                    _ => margin,
                })
            })
        };
        for margin in [[0, 0, 0, 0], [0, 0, 0, 255], [255, 255, 255, 255]] {
            let cover = without_player_frame(framed(margin).into(), "Spotify.exe").into_rgba8();
            assert_eq!(cover.dimensions(), (234, 234), "{margin:?}");
            assert_eq!(cover.get_pixel(0, 0).0, [33, 0, 90, 255]);
            assert_eq!(cover.get_pixel(233, 233).0, [10, 233, 90, 255]);
        }
        let store = "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify";
        assert_eq!(
            without_player_frame(framed([0; 4]).into(), store).width(),
            234
        );
        // Other players, and a cover that fills the whole picture, are left alone.
        let other = without_player_frame(framed([0; 4]).into(), "chrome.exe");
        assert_eq!(other.width(), 300);
        let whole =
            image::RgbaImage::from_fn(300, 300, |x, y| image::Rgba([x as u8, y as u8, 90, 255]));
        assert_eq!(
            without_player_frame(whole.into(), "Spotify.exe").width(),
            300
        );
    }

    #[test]
    fn crops_to_the_shape_of_the_layer() {
        // Three columns: red, green, blue.
        let row = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]].concat();
        let cover = MediaCover::from_rgba(3, 1, row.clone()).expect("pixels");
        assert_eq!(cover.cropped(1.0), (1, 1, vec![0, 255, 0, 255]));
        assert_eq!(cover.cropped(3.0), (3, 1, row));
        let tall = cover.cropped(0.1);
        assert_eq!((tall.0, tall.1), (1, 1));
    }

    #[test]
    fn detects_browser_app_icons_without_rejecting_real_covers() {
        // Transparent-corner square PNG from Chrome -> rejected.
        let transparent_icon = image::RgbaImage::from_fn(128, 128, |x, y| {
            let dx = x as f32 - 63.5;
            let dy = y as f32 - 63.5;
            if dx * dx + dy * dy <= 55.0 * 55.0 {
                image::Rgba([66, 133, 244, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        assert!(is_browser_app_icon_image(
            &transparent_icon.into(),
            "chrome"
        ));

        // Opaque black-corner Chrome signature icon -> rejected.
        let chrome_black = image::RgbaImage::from_fn(128, 128, |x, y| {
            let dx = x as f32 - 63.5;
            let dy = y as f32 - 63.5;
            if dx * dx + dy * dy < 24.0 * 24.0 {
                image::Rgba([66, 133, 244, 255])
            } else if dx * dx + dy * dy <= 58.0 * 58.0 {
                if y < 48 {
                    image::Rgba([234, 67, 53, 255])
                } else if x < 64 {
                    image::Rgba([52, 168, 83, 255])
                } else {
                    image::Rgba([251, 188, 5, 255])
                }
            } else {
                image::Rgba([0, 0, 0, 255])
            }
        });
        assert!(is_browser_app_icon_image(&chrome_black.into(), "chrome"));

        // Real opaque square cover from Chrome -> kept.
        let real_cover =
            image::RgbaImage::from_fn(256, 256, |x, y| image::Rgba([x as u8, y as u8, 40, 255]));
        assert!(!is_browser_app_icon_image(&real_cover.into(), "chrome"));

        // Circular artwork touching all four edges (transparent corners only) -> kept.
        let edge_touching = image::RgbaImage::from_fn(128, 128, |x, y| {
            let dx = x as f32 - 63.5;
            let dy = y as f32 - 63.5;
            if dx * dx + dy * dy <= 63.5 * 63.5 {
                image::Rgba([200, 100, 50, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        assert!(!is_browser_app_icon_image(&edge_touching.into(), "chrome"));
    }

    #[test]
    fn crops_symmetric_black_letterbox_only_on_landscape_browser_thumbnails() {
        // 1:1 dark minimalist cover is NOT cropped.
        let square_dark = image::RgbaImage::from_fn(200, 200, |x, y| {
            if !(30..170).contains(&y) {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([x as u8, 120, 180, 255])
            }
        });
        let kept_square = without_player_frame(square_dark.into(), "Chrome");
        assert_eq!((kept_square.width(), kept_square.height()), (200, 200));

        // 16:9 letterboxed image IS cropped.
        let letterboxed = image::RgbaImage::from_fn(320, 180, |x, y| {
            if !(25..155).contains(&y) {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([(x % 256) as u8, 120, 180, 255])
            }
        });
        let cropped = without_player_frame(letterboxed.clone().into(), "Chrome");
        assert_eq!((cropped.width(), cropped.height()), (320, 130));

        // Non-browser sources remain untouched.
        let untouched = without_player_frame(letterboxed.into(), "Spotify.exe");
        assert_eq!((untouched.width(), untouched.height()), (320, 180));

        // Pure-black images (square and landscape) are NOT cropped.
        let black_sq = image::RgbaImage::from_pixel(128, 128, image::Rgba([0, 0, 0, 255]));
        let kept_sq = without_player_frame(black_sq.into(), "Chrome");
        assert_eq!((kept_sq.width(), kept_sq.height()), (128, 128));

        let black_wide = image::RgbaImage::from_pixel(320, 180, image::Rgba([0, 0, 0, 255]));
        let kept_wide = without_player_frame(black_wide.into(), "Chrome");
        assert_eq!((kept_wide.width(), kept_wide.height()), (320, 180));

        // Bright pixel at x=w-1 prevents false letterbox cropping.
        let edge_bright = image::RgbaImage::from_fn(320, 180, |x, y| {
            if x == 319 || (25..155).contains(&y) {
                image::Rgba([180, 180, 180, 255])
            } else {
                image::Rgba([0, 0, 0, 255])
            }
        });
        let kept_edge = without_player_frame(edge_bright.into(), "Chrome");
        assert_eq!((kept_edge.width(), kept_edge.height()), (320, 180));
    }
}
