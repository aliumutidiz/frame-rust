//! Still picture wallpapers, scaled once for their window and handed to Windows.
//!
//! A web view needs some 170 MB and several processes to show one picture that never changes.
//! [`StillFrame`](crate::still_frame::StillFrame) needs the pixels on screen and nothing else.
//! Pictures that would look different without a browser are left to it: see [`load`].

use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;

use image::codecs::{jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};

use crate::still_frame::Picture;

/// How a picture fills its window, like CSS `object-fit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureFit {
    /// Fill the window and cut what does not fit.
    Cover,
    /// Show the whole picture, with black bars.
    Contain,
    /// Fill the window and distort the picture.
    Stretch,
    /// Keep the size of the picture, in display-independent pixels.
    Center,
}

/// Where a picture goes in its window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PictureLayout {
    /// Size of the window in pixels.
    pub width: u32,
    /// Size of the window in pixels.
    pub height: u32,
    pub fit: PictureFit,
    /// Which part stays in view when the picture is cut, from `0.0` (left or top) to `1.0`.
    pub position: (f32, f32),
    /// Mirror the window horizontally and vertically.
    pub flip: (bool, bool),
    /// Display scaling, `1.0` at 96 DPI. Only [`PictureFit::Center`] uses it.
    pub scale_factor: f32,
}

/// Reads a still PNG, JPEG, WebP or BMP picture.
///
/// Returns `None` when a browser has to show it: another format, an animation, a damaged file, or
/// colors that are not sRGB.
#[must_use]
pub fn load(path: &Path) -> Option<RgbImage> {
    let mut file = BufReader::new(File::open(path).ok()?);
    let format = ImageReader::new(&mut file)
        .with_guessed_format()
        .ok()?
        .format()?;
    file.rewind().ok()?;
    match format {
        ImageFormat::Png => {
            if !png_is_still_srgb(&mut file)? {
                return None;
            }
            file.rewind().ok()?;
            decode(PngDecoder::new(file).ok()?)
        }
        ImageFormat::Jpeg => {
            if !matches!(jpeg_components(&mut file)?, 1 | 3) {
                return None;
            }
            file.rewind().ok()?;
            decode(JpegDecoder::new(file).ok()?)
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(file).ok()?;
            (!decoder.has_animation()).then(|| decode(decoder))?
        }
        ImageFormat::Bmp => decode(image::codecs::bmp::BmpDecoder::new(file).ok()?),
        _ => None,
    }
}

fn decode(mut decoder: impl ImageDecoder) -> Option<RgbImage> {
    if let Some(profile) = decoder.icc_profile().ok()?
        && !is_srgb_profile(&profile)
    {
        return None;
    }
    decoder.set_limits(image::Limits::default()).ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);
    Some(over_black(picture))
}

/// The page of a web wallpaper is black where a picture is transparent.
fn over_black(picture: DynamicImage) -> RgbImage {
    if !picture.color().has_alpha() {
        return picture.into_rgb8();
    }
    let rgba = picture.into_rgba8();
    let mut rgb = RgbImage::new(rgba.width(), rgba.height());
    for (to, from) in rgb.pixels_mut().zip(rgba.pixels()) {
        let [r, g, b, a] = from.0;
        to.0 = [r, g, b].map(|c| ((u32::from(c) * u32::from(a) + 127) / 255) as u8);
    }
    rgb
}

/// Whether an ICC profile says it is sRGB, in ASCII or UTF-16 as the versions of the format do.
fn is_srgb_profile(profile: &[u8]) -> bool {
    profile.windows(4).any(|w| w == b"sRGB") || profile.windows(8).any(|w| w == b"\0s\0R\0G\0B")
}

/// Color components of a JPEG: four are CMYK, which the decoder would convert without a profile.
fn jpeg_components(file: &mut impl Read) -> Option<u8> {
    file.read_exact(&mut [0; 2]).ok()?;
    loop {
        let mut byte = [0];
        while byte[0] != 0xFF {
            file.read_exact(&mut byte).ok()?;
        }
        while byte[0] == 0xFF {
            file.read_exact(&mut byte).ok()?;
        }
        let marker = byte[0];
        if matches!(marker, 0x00 | 0x01 | 0xD0..=0xD8) {
            continue;
        }
        let mut length = [0; 2];
        file.read_exact(&mut length).ok()?;
        let length = u64::from(u16::from_be_bytes(length)).checked_sub(2)?;
        let mut data = Vec::new();
        file.take(length).read_to_end(&mut data).ok()?;
        match marker {
            // Start of frame, in all its variants.
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return data.get(5).copied(),
            0xD9 | 0xDA => return None,
            _ => {}
        }
    }
}

/// Reads the chunks before the pixels. `None` for a damaged file.
fn png_is_still_srgb(file: &mut impl Read) -> Option<bool> {
    /// White point and primaries of sRGB, as `cHRM` stores them.
    const PRIMARIES: [u32; 8] = [31270, 32900, 64000, 33000, 30000, 60000, 15000, 6000];
    const MAX_CHUNK: u64 = 64 * 1024 * 1024;

    file.read_exact(&mut [0; 8]).ok()?;
    let mut srgb = false;
    let mut plain = true;
    loop {
        let mut head = [0; 8];
        file.read_exact(&mut head).ok()?;
        let length = u64::from(u32::from_be_bytes(head[..4].try_into().ok()?));
        if &head[4..] == b"IDAT" {
            return Some(srgb || plain);
        }
        if length > MAX_CHUNK {
            return None;
        }
        let mut data = Vec::new();
        file.take(length + 4).read_to_end(&mut data).ok()?;
        let near = |at: usize, wanted: u32, by: u32| {
            data.get(at..at + 4)
                .and_then(|b| b.try_into().ok())
                .is_some_and(|b| u32::from_be_bytes(b).abs_diff(wanted) <= by)
        };
        match &head[4..] {
            b"acTL" | b"cICP" => return Some(false),
            b"sRGB" => srgb = true,
            b"gAMA" => plain &= near(0, 45455, 100),
            b"cHRM" => {
                plain &= PRIMARIES
                    .iter()
                    .enumerate()
                    .all(|(i, &p)| near(i * 4, p, 50))
            }
            _ => {}
        }
    }
}

/// The source pixels one pixel of the window is made of.
struct Mix {
    first: usize,
    weights: Vec<f32>,
}

/// For each pixel along one side of the window, what to mix, or `None` beside the picture.
///
/// Linear between the pixels when the picture grows, and an average over all of them when it
/// shrinks.
fn mixes(source: u32, window: u32, size: f64, position: f32, flip: bool) -> Vec<Option<Mix>> {
    let start = ((f64::from(window) - size) * f64::from(position.clamp(0.0, 1.0))).round();
    let step = f64::from(source) / size;
    let radius = step.max(1.0);
    let last = f64::from(source - 1);
    let mut mixes: Vec<_> = (0..window)
        .map(|pixel| {
            let along = f64::from(pixel) + 0.5 - start;
            if along < 0.0 || along >= size {
                return None;
            }
            let center = along * step - 0.5;
            let first = (center - radius).floor().max(0.0);
            let end = (center + radius).ceil().min(last);
            let mut weights: Vec<f32> = (first as usize..=end as usize)
                .map(|at| (1.0 - (at as f64 - center).abs() / radius).max(0.0) as f32)
                .collect();
            let sum: f32 = weights.iter().sum();
            weights.iter_mut().for_each(|w| *w /= sum);
            Some(Mix {
                first: first as usize,
                weights,
            })
        })
        .collect();
    if flip {
        mixes.reverse();
    }
    mixes
}

/// Draws `source` for a window. Needs no more memory than the result and one row.
#[must_use]
pub fn compose(source: &RgbImage, layout: &PictureLayout) -> Picture {
    let (width, height) = (layout.width.max(1), layout.height.max(1));
    let mut bgra = [0, 0, 0, 255].repeat(width as usize * height as usize);
    let (w, h) = (f64::from(source.width()), f64::from(source.height()));
    if w > 0.0 && h > 0.0 {
        let (fill_x, fill_y) = (f64::from(width) / w, f64::from(height) / h);
        let (scale_x, scale_y) = match layout.fit {
            PictureFit::Cover => (fill_x.max(fill_y), fill_x.max(fill_y)),
            PictureFit::Contain => (fill_x.min(fill_y), fill_x.min(fill_y)),
            PictureFit::Stretch => (fill_x, fill_y),
            PictureFit::Center => {
                let scale = f64::from(layout.scale_factor).max(0.1);
                (scale, scale)
            }
        };
        let (at_x, at_y) = layout.position;
        let columns = mixes(source.width(), width, w * scale_x, at_x, layout.flip.0);
        let rows = mixes(source.height(), height, h * scale_y, at_y, layout.flip.1);
        let stride = source.width() as usize * 3;
        let mut row = vec![0f32; stride];
        for (mix, out) in rows.iter().zip(bgra.chunks_exact_mut(width as usize * 4)) {
            let Some(mix) = mix else { continue };
            row.fill(0.0);
            for (weight, from) in mix
                .weights
                .iter()
                .zip(source.as_raw()[mix.first * stride..].chunks_exact(stride))
            {
                for (sum, &value) in row.iter_mut().zip(from) {
                    *sum += weight * f32::from(value);
                }
            }
            for (mix, pixel) in columns.iter().zip(out.as_chunks_mut::<4>().0) {
                let Some(mix) = mix else { continue };
                let mut rgb = [0f32; 3];
                for (weight, from) in mix
                    .weights
                    .iter()
                    .zip(row[mix.first * 3..].as_chunks::<3>().0)
                {
                    for (sum, value) in rgb.iter_mut().zip(from) {
                        *sum += weight * value;
                    }
                }
                let [r, g, b] = rgb.map(|c| (c + 0.5) as u8);
                *pixel = [b, g, r, 255];
            }
        }
    }
    Picture {
        width,
        height,
        bgra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(width: u32, height: u32, fit: PictureFit) -> PictureLayout {
        PictureLayout {
            width,
            height,
            fit,
            position: (0.5, 0.5),
            flip: (false, false),
            scale_factor: 1.0,
        }
    }

    /// The red channel, row after row.
    fn reds(picture: &Picture) -> Vec<u8> {
        picture
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[2])
            .collect()
    }

    fn columns(values: &[u8], height: u32) -> RgbImage {
        RgbImage::from_fn(values.len() as u32, height, |x, _| {
            image::Rgb([values[x as usize]; 3])
        })
    }

    #[test]
    fn a_picture_of_the_size_of_the_window_is_not_changed() {
        let source = RgbImage::from_fn(7, 5, |x, y| image::Rgb([x as u8, y as u8, 200]));
        for fit in [
            PictureFit::Cover,
            PictureFit::Contain,
            PictureFit::Stretch,
            PictureFit::Center,
        ] {
            let out = compose(&source, &layout(7, 5, fit));
            for (to, from) in out.bgra.as_chunks::<4>().0.iter().zip(source.pixels()) {
                assert_eq!(*to, [from.0[2], from.0[1], from.0[0], 255], "{fit:?}");
            }
        }
    }

    #[test]
    fn position_picks_the_part_that_stays_in_view() {
        let source = columns(&[10, 20, 30, 40], 2);
        let mut at = layout(2, 2, PictureFit::Cover);
        assert_eq!(reds(&compose(&source, &at))[..2], [20, 30]);
        at.position.0 = 0.0;
        assert_eq!(reds(&compose(&source, &at))[..2], [10, 20]);
        at.position.0 = 1.0;
        assert_eq!(reds(&compose(&source, &at))[..2], [30, 40]);
        at.flip.0 = true;
        assert_eq!(reds(&compose(&source, &at))[..2], [40, 30]);
    }

    #[test]
    fn contain_leaves_black_bars_and_shrinking_averages() {
        let out = compose(&columns(&[100; 4], 2), &layout(2, 3, PictureFit::Contain));
        assert_eq!(reds(&out), [0, 0, 100, 100, 0, 0]);
        let out = compose(
            &columns(&[0, 200, 0, 200, 0, 200], 6),
            &layout(2, 2, PictureFit::Stretch),
        );
        assert!(
            reds(&out).iter().all(|&r| (80..=120).contains(&r)),
            "{:?}",
            reds(&out)
        );
    }

    #[test]
    fn center_follows_display_scaling() {
        let mut at = layout(6, 2, PictureFit::Center);
        at.scale_factor = 2.0;
        let out = compose(&columns(&[90], 1), &at);
        assert_eq!(reds(&out)[..6], [0, 0, 90, 90, 0, 0]);
    }

    #[test]
    fn only_plain_pictures_are_loaded() {
        let dir = std::env::temp_dir().join(format!("frame-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("picture");
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 100, 50, 128]))
            .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        std::fs::write(&path, &png).unwrap();
        // Half transparent over black. The name of the file does not matter.
        assert_eq!(load(&path).unwrap().get_pixel(0, 0).0, [100, 50, 25]);

        // After the signature and IHDR. The checksums are not looked at for these.
        for (name, data) in [
            (b"acTL", vec![0; 8]),
            (b"cICP", vec![9, 16, 0, 1]),
            (b"gAMA", 100_000u32.to_be_bytes().to_vec()),
        ] {
            let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
            chunk.extend_from_slice(name);
            chunk.extend_from_slice(&data);
            chunk.extend_from_slice(&[0; 4]);
            let mut changed = png.clone();
            changed.splice(33..33, chunk);
            std::fs::write(&path, &changed).unwrap();
            assert!(load(&path).is_none(), "{}", String::from_utf8_lossy(name));
        }
        std::fs::write(&path, &png[..40]).unwrap();
        assert!(load(&path).is_none(), "cut off");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn counts_the_components_of_a_jpeg() {
        let frame = |components: u8| {
            let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0xFF, 0xC0, 0xFF, 0xC0, 0, 8];
            bytes.extend_from_slice(&[8, 0, 1, 0, 1, components]);
            bytes
        };
        assert_eq!(jpeg_components(&mut &frame(4)[..]), Some(4));
        assert_eq!(jpeg_components(&mut &frame(3)[..]), Some(3));
        assert_eq!(jpeg_components(&mut &b"\xFF\xD8"[..]), None);
    }

    #[test]
    fn knows_an_srgb_profile_by_its_name() {
        assert!(is_srgb_profile(b"desc sRGB IEC61966-2.1"));
        assert!(is_srgb_profile(b"mluc\0s\0R\0G\0B"));
        assert!(!is_srgb_profile(b"desc Display P3"));
    }
}
