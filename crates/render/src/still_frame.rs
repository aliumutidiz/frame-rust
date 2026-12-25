//! The last picture of a wallpaper, left in its window while the scene is unloaded.
//!
//! "Free GPU memory when paused" drops the swapchain with everything else, and the desktop would
//! show through the window until the scene is loaded again. The picture is a `DirectComposition`
//! surface above the swapchain of `wgpu`: some 8 MB at 1080p, with no graphics device behind it.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HMODULE, HWND, POINT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionDevice,
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::Interface;

use crate::error::{RenderError, Result};

/// Good enough for a second on screen, and well under 1 MB at 1080p.
const JPEG_QUALITY: u8 = 90;

/// Opaque BGRA8 pixels, row after row.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Picture {
    /// File of the picture for a window of this size, inside the cache of its wallpaper.
    #[must_use]
    pub fn file_in(dir: &Path, width: u32, height: u32) -> PathBuf {
        dir.join(frame_scene::wallpaper_cache::last_frame_file(width, height))
    }

    /// Reads the picture saved for a window of this size, if there is one.
    #[must_use]
    pub fn load(dir: &Path, width: u32, height: u32) -> Option<Self> {
        let bytes = std::fs::read(Self::file_in(dir, width, height)).ok()?;
        let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).ok()?;
        if (image.width(), image.height()) != (width, height) {
            return None;
        }
        let mut bgra = image.into_rgba8().into_raw();
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        Some(Self {
            width,
            height,
            bgra,
        })
    }

    /// Replaces the saved picture. Returns the size of the file.
    ///
    /// # Errors
    ///
    /// Fails when the picture cannot be written.
    pub fn save(&self, dir: &Path) -> std::io::Result<usize> {
        let mut rgb = Vec::with_capacity(self.bgra.len() / 4 * 3);
        for &[b, g, r, _] in self.bgra.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[r, g, b]);
        }
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY)
            .encode(
                &rgb,
                self.width,
                self.height,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(std::io::Error::other)?;
        std::fs::create_dir_all(dir)?;
        let file = Self::file_in(dir, self.width, self.height);
        let partial = file.with_extension("tmp");
        std::fs::write(&partial, &jpeg)?;
        std::fs::rename(&partial, &file)?;
        Ok(jpeg.len())
    }
}

/// A picture over the wallpaper of a window, until this is dropped.
pub struct StillFrame {
    device: IDCompositionDesktopDevice,
    target: IDCompositionTarget,
    _visual: IDCompositionVisual2,
    _surface: IDCompositionSurface,
}

impl StillFrame {
    /// Shows `picture` in `hwnd`, a window of this process with no other `StillFrame`.
    ///
    /// # Errors
    ///
    /// Fails when Windows refuses the device or a composition object.
    pub fn show(hwnd: isize, picture: &Picture) -> Result<Self> {
        let stride = picture.width as usize * 4;
        if picture.width == 0 || picture.bgra.len() != stride * picture.height as usize {
            return Err(RenderError::Io("the picture has the wrong size".into()));
        }
        Self::compose(hwnd, picture)
            .map_err(|e| RenderError::SurfaceCreation(format!("last frame: {e}")))
    }

    /// Whether Windows dropped the picture, as it does when the desktop compositor restarts.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        self.device
            .cast::<IDCompositionDevice>()
            // SAFETY: A live composition device, asked on the thread that made it.
            .and_then(|device| unsafe { device.CheckDeviceState() })
            .is_ok_and(|valid| !valid.as_bool())
    }

    fn compose(hwnd: isize, picture: &Picture) -> windows::core::Result<Self> {
        let mut d3d: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        // SAFETY: Out pointers to locals. The software device only copies the picture and goes away
        // at the end of this function; it does not wake the graphics card.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                Some(&mut context),
            )?;
        }
        let missing = || windows::core::Error::from(windows::Win32::Foundation::E_POINTER);
        let d3d = d3d.ok_or_else(missing)?;
        let context = context.ok_or_else(missing)?;
        // SAFETY: All objects are used on this thread and outlive the calls. `BeginDraw` gives a
        // texture with room for the whole surface at `offset`, and `bgra` holds `height` rows.
        unsafe {
            let device: IDCompositionDesktopDevice = DCompositionCreateDevice2(None)?;
            let factory = device.CreateSurfaceFactory(&d3d.cast::<IDXGIDevice>()?)?;
            let surface = factory.CreateSurface(
                picture.width,
                picture.height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_IGNORE,
            )?;
            let mut offset = POINT::default();
            let texture: ID3D11Texture2D = surface.BeginDraw(None, &mut offset)?;
            let (left, top) = (offset.x.max(0) as u32, offset.y.max(0) as u32);
            context.UpdateSubresource(
                &texture,
                0,
                Some(&D3D11_BOX {
                    left,
                    top,
                    front: 0,
                    right: left + picture.width,
                    bottom: top + picture.height,
                    back: 1,
                }),
                picture.bgra.as_ptr().cast(),
                picture.width * 4,
                0,
            );
            surface.EndDraw()?;
            // The swapchain uses the other place there is in a window, the one below.
            let target = device.CreateTargetForHwnd(HWND(hwnd as *mut _), true)?;
            let visual = device.CreateVisual()?;
            visual.SetContent(&surface)?;
            target.SetRoot(&visual)?;
            device.Commit()?;
            device.WaitForCommitCompletion()?;
            Ok(Self {
                device,
                target,
                _visual: visual,
                _surface: surface,
            })
        }
    }
}

impl Drop for StillFrame {
    fn drop(&mut self) {
        // SAFETY: Takes the picture off the window; the window may be gone already.
        unsafe {
            let _ = self.target.SetRoot(None);
            let _ = self.device.Commit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_picture_comes_back_the_same_size_and_nearly_the_same_color() {
        let dir = std::env::temp_dir().join(format!("frame-still-{}", std::process::id()));
        let picture = Picture {
            width: 64,
            height: 32,
            bgra: [200, 120, 40, 255].repeat(64 * 32),
        };
        assert!(picture.save(&dir).unwrap() > 0);
        let back = Picture::load(&dir, 64, 32).unwrap();
        assert_eq!(back.bgra.len(), picture.bgra.len());
        for (a, b) in back.bgra.iter().zip(&picture.bgra) {
            assert!(a.abs_diff(*b) <= 4, "{a} {b}");
        }
        assert!(Picture::load(&dir, 32, 64).is_none(), "another monitor");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_picture_with_missing_rows_is_refused() {
        let picture = Picture {
            width: 4,
            height: 4,
            bgra: vec![0; 4 * 4 * 3],
        };
        assert!(StillFrame::show(0, &picture).is_err());
    }
}
