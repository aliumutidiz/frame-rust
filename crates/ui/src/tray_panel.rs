//! The panel of the tray icon: a small window like the flyouts of Windows 11, with the picture of
//! the wallpaper, playback buttons and pages for the speed, the recent wallpapers and the
//! playlists. Window, drawing tools and pictures exist only while it is open.

use std::cell::RefCell;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use frame_widgets::format::{Align, Weight};
use frame_widgets::win::surface::Surface;
use frame_widgets::win::text::{Style, Typesetter};
use image::DynamicImage;
use image::imageops::FilterType;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_END_CLOSED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES, D2D1_CAP_STYLE_ROUND,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_LINE_JOIN_ROUND, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1Brush, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromPoint, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VIRTUAL_KEY};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HWND_TOPMOST,
    IDC_ARROW, KillTimer, LoadCursorW, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_NOSIZE,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, UnregisterClassW,
    WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};
use windows::core::{BOOL, Interface, PCWSTR, Result};
use windows_numerics::Vector2;

/// Sizes in pixels at 100 % scaling.
const WIDTH: f32 = 300.0;
const PAD: f32 = 12.0;
const PICTURE_H: f32 = 155.0;
const TITLE_H: f32 = 40.0;
const BUTTONS_H: f32 = 44.0;
const ROW_H: f32 = 34.0;
const THUMB_ROW_H: f32 = 48.0;
const THUMB: [f32; 2] = [68.0, 38.0];
const USAGE_H: f32 = 22.0;
const LINE_H: f32 = 13.0;
/// Between the panel and the edges of the desktop.
const MARGIN: f32 = 12.0;

/// How far the panel slides in, over how many steps of 10 ms.
const SLIDE: f32 = 14.0;
const SLIDE_STEPS: u32 = 10;
const SLIDE_TIMER: usize = 1;

/// Sent when the mouse has left the window (`winuser.h`, behind a feature of its own).
const WM_MOUSELEAVE: u32 = 0x02A3;
const DWMWCP_ROUND: u32 = 2;
/// Blurred glass of short-lived windows.
const DWMSBT_TRANSIENTWINDOW: u32 = 3;

/// Largest picture decoded, as bytes in memory.
const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;

const RELOAD: char = '\u{E72C}';
const VOLUME: char = '\u{E767}';
const MUTED: char = '\u{E74F}';
const CHEVRON: char = '\u{E76C}';
const BACK: char = '\u{E76B}';
const CHECK: char = '\u{E73E}';
const PICTURE: char = '\u{E8B9}';

const TEXT: [f32; 4] = [1.0, 1.0, 1.0, 0.96];
const QUIET: [f32; 4] = [1.0, 1.0, 1.0, 0.7];
const FAINT: [f32; 4] = [1.0, 1.0, 1.0, 0.3];
const LINE: [f32; 4] = [1.0, 1.0, 1.0, 0.1];
const HOVER: [f32; 4] = [1.0, 1.0, 1.0, 0.08];
const PRESSED: [f32; 4] = [1.0, 1.0, 1.0, 0.05];
/// Over the glass, so that the texts can be read whatever is behind it.
const TINT: [f32; 4] = [0.10, 0.10, 0.11, 0.55];
/// Over the blurred picture of the wallpaper: dark enough for white texts on a white one.
const SHADE: [f32; 4] = [0.07, 0.07, 0.08, 0.6];
/// The blurred picture is this much smaller than the panel, and blurred by so many of its pixels.
const BLUR_SHRINK: f32 = 5.0;
const BLUR: f32 = 7.0;
/// Where Windows has no glass.
const SOLID: [f32; 4] = [0.17, 0.17, 0.17, 1.0];

static NEXT_CLASS: AtomicUsize = AtomicUsize::new(1);

/// The playback speeds offered.
pub(crate) const SPEEDS: [f32; 7] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

/// What the user chose.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum PanelAction {
    Reload,
    Previous,
    TogglePause,
    Next,
    ToggleMute,
    OpenApp,
    Exit,
    Speed(f32),
    /// Index into [`PanelModel::recents`].
    Recent(usize),
    /// Index into [`PanelModel::playlists`].
    Playlist(usize),
}

/// Texts of the panel in the user's language.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PanelWords {
    pub open: String,
    pub speed: String,
    pub recents: String,
    pub playlists: String,
    pub exit: String,
}

/// A wallpaper of the recent ones.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PanelEntry {
    pub title: String,
    pub picture: Option<PathBuf>,
}

/// What the panel shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PanelModel {
    pub words: PanelWords,
    /// Right to left.
    pub rtl: bool,
    /// Title of the wallpaper, or that there is none.
    pub title: String,
    /// Whether a wallpaper is on screen.
    pub playing: bool,
    pub picture: Option<PathBuf>,
    pub paused: bool,
    pub muted: bool,
    /// `None` when the wallpaper has no speed.
    pub speed: Option<f32>,
    pub recents: Vec<PanelEntry>,
    /// Names, and whether it is the one that plays.
    pub playlists: Vec<(String, bool)>,
    /// Share of the processor in percent and memory in MB.
    pub cpu: Option<f32>,
    pub memory: Option<f32>,
    /// The same of the graphics card.
    pub gpu: Option<f32>,
    pub gpu_memory: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Main,
    Speed,
    Recents,
    Playlists,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Does {
    Act(PanelAction),
    Go(Page),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Glyph {
    Font(char),
    Play,
    Pause,
    Previous,
    Next,
}

#[derive(Debug, Clone, PartialEq)]
enum Look {
    Picture,
    Title(String),
    Button(Glyph),
    /// A text, a quiet value at its end, and whether it leads to a page.
    Row {
        text: String,
        value: String,
        leads: bool,
        checked: bool,
    },
    Thumb(usize),
    Usage(String, String),
    Heading(String),
    Line,
}

#[derive(Debug, Clone, PartialEq)]
struct Item {
    /// Left, top, width and height, as for a text that runs from left to right.
    area: [f32; 4],
    look: Look,
    /// `None` for what cannot be chosen now.
    does: Option<Does>,
}

/// `text` marked to run in the direction of its first letter, whatever is around it.
fn directed(text: &str) -> String {
    let leftwards = text
        .chars()
        .find(|c| c.is_alphabetic())
        .is_some_and(|c| matches!(c, '\u{590}'..='\u{8FF}' | '\u{FB1D}'..='\u{FEFC}'));
    let mark = if leftwards { '\u{202B}' } else { '\u{202A}' };
    format!("{mark}{text}\u{202C}")
}

fn speed_text(speed: f32) -> String {
    format!("{speed}×")
}

/// What is on a page, from top to bottom, and how high it is.
fn lay_out(model: &PanelModel, page: Page) -> (Vec<Item>, f32) {
    let mut items = Vec::new();
    let inner = WIDTH - 2.0 * PAD;
    let row = |text: &str, value: String, leads, checked| Look::Row {
        text: text.to_string(),
        value,
        leads,
        checked,
    };
    let mut y = PAD;
    // Rows reach further out than texts, so that their highlight stands around the text.
    let add = |items: &mut Vec<Item>, y: &mut f32, height: f32, look: Look, does| {
        let wide = matches!(look, Look::Row { .. } | Look::Thumb(_) | Look::Heading(_));
        let out = if wide { PAD - 6.0 } else { 0.0 };
        items.push(Item {
            area: [PAD - out, *y, inner + 2.0 * out, height],
            look,
            does,
        });
        *y += height;
    };
    match page {
        Page::Main => {
            if model.playing {
                add(&mut items, &mut y, PICTURE_H, Look::Picture, None);
                y += 4.0;
            }
            let title = Look::Title(model.title.clone());
            add(&mut items, &mut y, TITLE_H, title, None);
            let buttons = [
                (Glyph::Font(RELOAD), PanelAction::Reload, model.playing),
                (
                    Glyph::Previous,
                    PanelAction::Previous,
                    !model.recents.is_empty(),
                ),
                (
                    if model.paused {
                        Glyph::Play
                    } else {
                        Glyph::Pause
                    },
                    PanelAction::TogglePause,
                    model.playing,
                ),
                (Glyph::Next, PanelAction::Next, true),
                (
                    Glyph::Font(if model.muted { MUTED } else { VOLUME }),
                    PanelAction::ToggleMute,
                    true,
                ),
            ];
            let slot = inner / buttons.len() as f32;
            for (i, (glyph, action, can)) in buttons.into_iter().enumerate() {
                items.push(Item {
                    area: [PAD + slot * i as f32, y, slot, BUTTONS_H],
                    look: Look::Button(glyph),
                    does: can.then_some(Does::Act(action)),
                });
            }
            y += BUTTONS_H + 2.0;
            add(&mut items, &mut y, LINE_H, Look::Line, None);
            add(
                &mut items,
                &mut y,
                ROW_H,
                row(&model.words.open, String::new(), false, false),
                Some(Does::Act(PanelAction::OpenApp)),
            );
            if let Some(speed) = model.speed {
                add(
                    &mut items,
                    &mut y,
                    ROW_H,
                    row(&model.words.speed, speed_text(speed), true, false),
                    Some(Does::Go(Page::Speed)),
                );
            }
            if !model.recents.is_empty() {
                add(
                    &mut items,
                    &mut y,
                    ROW_H,
                    row(&model.words.recents, String::new(), true, false),
                    Some(Does::Go(Page::Recents)),
                );
            }
            if !model.playlists.is_empty() {
                let current = model.playlists.iter().find(|(_, plays)| *plays);
                let current = current.map(|(name, _)| name.clone()).unwrap_or_default();
                add(
                    &mut items,
                    &mut y,
                    ROW_H,
                    row(&model.words.playlists, current, true, false),
                    Some(Does::Go(Page::Playlists)),
                );
            }
            if model.playing {
                add(&mut items, &mut y, LINE_H, Look::Line, None);
                let usage = |value: Option<f32>, digits: usize, unit: &str| match value {
                    Some(v) => format!("{v:.digits$} {unit}"),
                    None => "–".to_string(),
                };
                for (name, value) in [
                    ("CPU", usage(model.cpu, 1, "%")),
                    ("RAM", usage(model.memory, 0, "MB")),
                    ("GPU", usage(model.gpu, 1, "%")),
                    ("VRAM", usage(model.gpu_memory, 0, "MB")),
                ] {
                    let look = Look::Usage(name.into(), value);
                    add(&mut items, &mut y, USAGE_H, look, None);
                }
            }
            add(&mut items, &mut y, LINE_H, Look::Line, None);
            add(
                &mut items,
                &mut y,
                ROW_H,
                row(&model.words.exit, String::new(), false, false),
                Some(Does::Act(PanelAction::Exit)),
            );
        }
        Page::Speed | Page::Recents | Page::Playlists => {
            let heading = match page {
                Page::Speed => &model.words.speed,
                Page::Recents => &model.words.recents,
                _ => &model.words.playlists,
            };
            y = PAD - 4.0;
            add(
                &mut items,
                &mut y,
                ROW_H + 2.0,
                Look::Heading(heading.clone()),
                Some(Does::Go(Page::Main)),
            );
            y += 4.0;
            match page {
                Page::Speed => {
                    for speed in SPEEDS {
                        let on = model.speed.is_some_and(|s| (s - speed).abs() < 0.01);
                        add(
                            &mut items,
                            &mut y,
                            ROW_H,
                            row(&speed_text(speed), String::new(), false, on),
                            Some(Does::Act(PanelAction::Speed(speed))),
                        );
                    }
                }
                Page::Recents => {
                    for i in 0..model.recents.len() {
                        add(
                            &mut items,
                            &mut y,
                            THUMB_ROW_H,
                            Look::Thumb(i),
                            Some(Does::Act(PanelAction::Recent(i))),
                        );
                    }
                }
                _ => {
                    for (i, (name, on)) in model.playlists.iter().enumerate() {
                        add(
                            &mut items,
                            &mut y,
                            ROW_H,
                            row(name, String::new(), false, *on),
                            Some(Does::Act(PanelAction::Playlist(i))),
                        );
                    }
                }
            }
        }
    }
    (items, y + PAD - 6.0)
}

/// Where the panel goes: over the middle of the icon and beside the taskbar, inside `work`. All
/// in pixels, as left and top.
fn place(icon: RECT, work: RECT, size: [i32; 2], margin: i32) -> [i32; 2] {
    let [width, height] = size;
    let middle = i32::midpoint(icon.left, icon.right);
    let left = (middle - width / 2)
        .min(work.right - margin - width)
        .max(work.left + margin);
    // Above the icon where there is room (the taskbar at the bottom, or one that hides itself).
    let bottom = work.bottom.min(icon.top.max(work.top)) - margin;
    let top = if bottom - height >= work.top {
        bottom - height
    } else {
        (icon.bottom + margin)
            .max(work.top + margin)
            .min(work.bottom - margin - height)
            .max(work.top)
    };
    [left, top]
}

/// A picture cut to the size it is shown in, premultiplied blue, green, red and alpha.
struct Cut {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

fn open_picture(path: &Path) -> Option<DynamicImage> {
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODED_BYTES);
    reader.limits(limits);
    reader.decode().ok()
}

/// Fills `width` by `height` with the middle of `picture`.
fn cut_to_fit(picture: &DynamicImage, width: u32, height: u32) -> Cut {
    let small = picture.resize_to_fill(width, height, FilterType::CatmullRom);
    premultiplied(small.to_rgba8())
}

/// The picture as if seen through frosted glass behind a panel of `size`.
fn frosted(picture: &DynamicImage, size: [f32; 2]) -> Cut {
    let [width, height] = size.map(|v| (v / BLUR_SHRINK).ceil() as u32);
    let small = picture.resize_to_fill(width, height, FilterType::Triangle);
    premultiplied(image::imageops::blur(&small.to_rgba8(), BLUR))
}

fn premultiplied(picture: image::RgbaImage) -> Cut {
    let (width, height) = picture.dimensions();
    let mut bgra = picture.into_raw();
    for p in bgra.as_chunks_mut::<4>().0 {
        let a = u32::from(p[3]);
        let over = |v: u8| (u32::from(v) * a / 255) as u8;
        *p = [over(p[2]), over(p[1]), over(p[0]), p[3]];
    }
    Cut {
        width,
        height,
        bgra,
    }
}

/// The drawing tools, in software: no GPU device is made for a menu.
struct Tools {
    factory: ID2D1Factory,
    target: ID2D1DCRenderTarget,
    text: Typesetter,
    round: ID2D1StrokeStyle,
    icons: &'static str,
}

impl Tools {
    fn new() -> Result<Self> {
        // SAFETY: plain factory creation; the render target draws into DCs bound before use.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let target = factory.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                ..Default::default()
            })?;
            let round = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    ..Default::default()
                },
                None,
            )?;
            let text = Typesetter::new()?;
            // Windows 11 has the newer drawings, Windows 10 the same ones under the older name.
            let icons = if text.has_family("Segoe Fluent Icons") {
                "Segoe Fluent Icons"
            } else {
                "Segoe MDL2 Assets"
            };
            Ok(Self {
                factory,
                target,
                text,
                round,
                icons,
            })
        }
    }

    fn brush(&self, [r, g, b, a]: [f32; 4]) -> Result<ID2D1Brush> {
        // SAFETY: creating a brush on the render target.
        unsafe {
            self.target
                .CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None)?
                .cast()
        }
    }

    fn fill(&self, area: [f32; 4], radius: f32, color: [f32; 4]) -> Result<()> {
        let brush = self.brush(color)?;
        // SAFETY: drawing on the bound target.
        unsafe {
            self.target
                .FillRoundedRectangle(&rounded(area, radius), &brush);
        }
        Ok(())
    }

    fn write(&self, text: &str, style: &Style, area: [f32; 4], color: [f32; 4]) -> Result<()> {
        let [x, y, w, h] = area;
        let layout = self.text.layout(&directed(text), style, w, h)?;
        let brush = self.brush(color)?;
        // SAFETY: drawing on the bound target.
        unsafe {
            self.target.DrawTextLayout(
                Vector2 { x, y },
                &layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
        Ok(())
    }

    fn icon(&self, icon: char, size: f32, area: [f32; 4], color: [f32; 4]) -> Result<()> {
        let style = Style {
            font: self.icons,
            size,
            ..Style::default()
        };
        self.write(&icon.to_string(), &style, area, color)
    }

    /// A filled shape with slightly rounded corners.
    fn shape(&self, points: &[[f32; 2]], color: [f32; 4]) -> Result<()> {
        let Some((first, rest)) = points.split_first() else {
            return Ok(());
        };
        let at = |[x, y]: [f32; 2]| Vector2 { x, y };
        let brush = self.brush(color)?;
        // SAFETY: the sink is filled and closed before the geometry is drawn on the bound target.
        unsafe {
            let geometry = self.factory.CreatePathGeometry()?;
            let sink = geometry.Open()?;
            sink.BeginFigure(at(*first), D2D1_FIGURE_BEGIN_FILLED);
            for p in rest {
                sink.AddLine(at(*p));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            self.target.FillGeometry(&geometry, &brush, None);
            self.target
                .DrawGeometry(&geometry, &brush, 1.6, &self.round);
        }
        Ok(())
    }

    /// The playback signs, around the middle of `area`.
    fn sign(&self, glyph: Glyph, area: [f32; 4], color: [f32; 4]) -> Result<()> {
        let (x, y) = (area[0] + area[2] / 2.0, area[1] + area[3] / 2.0);
        let wedge = |tip: f32, base: f32, half: f32| {
            [[x + base, y - half], [x + tip, y], [x + base, y + half]]
        };
        match glyph {
            Glyph::Font(icon) => self.icon(icon, 17.0, area, color)?,
            Glyph::Play => self.shape(&wedge(8.0, -5.5, 8.0), color)?,
            Glyph::Pause => {
                for left in [-6.5, 2.0] {
                    self.fill([x + left, y - 8.5, 4.5, 17.0], 1.4, color)?;
                }
            }
            Glyph::Next | Glyph::Previous => {
                let to = if glyph == Glyph::Next { 1.0 } else { -1.0 };
                self.shape(&wedge(-0.6 * to, -9.4 * to, 5.6), color)?;
                self.shape(&wedge(9.4 * to, 0.8 * to, 5.6), color)?;
            }
        }
        Ok(())
    }

    /// `cut` in `area`, with round corners and a hair of light around it.
    fn picture(&self, cut: Option<&Cut>, area: [f32; 4], radius: f32) -> Result<()> {
        if let Some(cut) = cut {
            self.stretch(cut, area, radius)?;
        } else {
            self.fill(area, radius, HOVER)?;
            self.icon(PICTURE, area[3].min(110.0) * 0.32, area, FAINT)?;
        }
        let [x, y, w, h] = area;
        let brush = self.brush([1.0, 1.0, 1.0, 0.12])?;
        // SAFETY: drawing on the bound target.
        unsafe {
            self.target.DrawRoundedRectangle(
                &rounded([x + 0.5, y + 0.5, w - 1.0, h - 1.0], radius),
                &brush,
                1.0,
                None,
            );
        }
        Ok(())
    }

    /// Fills `area` with `cut`.
    fn stretch(&self, cut: &Cut, area: [f32; 4], radius: f32) -> Result<()> {
        let properties = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        // SAFETY: the pixels are `width * height` 4-byte ones, copied during the call; the
        // rest draws on the bound target.
        unsafe {
            let bitmap = self.target.CreateBitmap(
                D2D_SIZE_U {
                    width: cut.width,
                    height: cut.height,
                },
                Some(cut.bgra.as_ptr().cast()),
                cut.width * 4,
                &properties,
            )?;
            let brush = self.target.CreateBitmapBrush(&bitmap, None, None)?;
            brush.SetTransform(
                &(windows_numerics::Matrix3x2::scale(
                    area[2] / cut.width as f32,
                    area[3] / cut.height as f32,
                ) * windows_numerics::Matrix3x2::translation(area[0], area[1])),
            );
            brush.SetInterpolationMode(D2D1_BITMAP_INTERPOLATION_MODE_LINEAR);
            self.target
                .FillRoundedRectangle(&rounded(area, radius), &brush);
        }
        Ok(())
    }
}

fn rounded([x, y, w, h]: [f32; 4], radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        radiusX: radius,
        radiusY: radius,
    }
}

struct State {
    model: PanelModel,
    page: Page,
    items: Vec<Item>,
    /// Height of the page, which may be more than the window shows.
    content: f32,
    scroll: f32,
    /// Size of the window, and its place once it has slid in.
    size: [f32; 2],
    home: [i32; 2],
    slid: u32,
    scale: f32,
    glass: bool,
    hover: Option<usize>,
    pressed: Option<usize>,
    /// The item chosen with the keyboard.
    focus: Option<usize>,
    tracking: bool,
    closed: bool,
    actions: Vec<PanelAction>,
    surface: Surface,
    tools: Tools,
    picture: Option<Cut>,
    /// The same picture, blurred: what the panel stands on.
    ground: Option<Cut>,
    thumbs: Vec<Option<Cut>>,
}

impl State {
    fn pixels(&self, length: f32) -> u32 {
        (length * self.scale).round().max(1.0) as u32
    }

    /// Shows `frame`, or the preview of the wallpaper when there is none.
    fn load_picture(&mut self, frame: Option<DynamicImage>) {
        let (w, h) = (self.pixels(WIDTH - 2.0 * PAD), self.pixels(PICTURE_H));
        let picture = frame.or_else(|| self.model.picture.as_deref().and_then(open_picture));
        self.picture = picture.as_ref().map(|p| cut_to_fit(p, w, h));
        self.ground = picture.as_ref().map(|p| frosted(p, self.size));
    }

    fn arrange(&mut self) {
        (self.items, self.content) = lay_out(&self.model, self.page);
        self.scroll = self.scroll.clamp(0.0, self.overflow());
        let len = self.items.len();
        for at in [&mut self.hover, &mut self.pressed, &mut self.focus] {
            *at = at.filter(|i| *i < len);
        }
    }

    fn overflow(&self) -> f32 {
        (self.content - self.size[1]).max(0.0)
    }

    fn go(&mut self, page: Page) {
        let from = self.page;
        self.page = page;
        self.scroll = 0.0;
        (self.hover, self.pressed) = (None, None);
        if page == Page::Recents && self.thumbs.is_empty() {
            let (w, h) = (self.pixels(THUMB[0]), self.pixels(THUMB[1]));
            self.thumbs = self
                .model
                .recents
                .iter()
                .map(|e| {
                    let picture = open_picture(e.picture.as_deref()?)?;
                    Some(cut_to_fit(&picture, w, h))
                })
                .collect();
        }
        self.arrange();
        // With the keyboard, back on the row that led away.
        if self.focus.is_some() {
            self.focus = self
                .items
                .iter()
                .position(|i| i.does == Some(Does::Go(from)))
                .or(Some(0));
        }
    }

    /// Where an item is on the window.
    fn shown(&self, item: &Item) -> [f32; 4] {
        let [x, y, w, h] = item.area;
        let x = if self.model.rtl { WIDTH - x - w } else { x };
        [x, y - self.scroll, w, h]
    }

    fn item_at(&self, x: f32, y: f32) -> Option<usize> {
        self.items.iter().position(|item| {
            let [l, t, w, h] = self.shown(item);
            item.does.is_some() && x >= l && x < l + w && y >= t && y < t + h
        })
    }

    fn choose(&mut self, at: usize) {
        match self.items.get(at).and_then(|i| i.does) {
            Some(Does::Go(page)) => self.go(page),
            Some(Does::Act(action)) => {
                self.actions.push(action);
                // The buttons can be pressed again and again; the rest is done with the panel.
                if !matches!(self.items[at].look, Look::Button(_)) {
                    self.closed = true;
                }
            }
            None => {}
        }
    }

    fn move_focus(&mut self, by: isize) {
        let can: Vec<usize> = (0..self.items.len())
            .filter(|i| self.items[*i].does.is_some())
            .collect();
        if can.is_empty() {
            return;
        }
        let count = can.len() as isize;
        let at = self
            .focus
            .and_then(|f| can.iter().position(|i| *i == f))
            .map_or(if by > 0 { 0 } else { count - 1 }, |at| {
                (at as isize + by).rem_euclid(count)
            });
        let item = can[at as usize];
        self.focus = Some(item);
        let [_, top, _, height] = self.items[item].area;
        self.scroll = self
            .scroll
            .min(top - PAD)
            .max(top + height + PAD - self.size[1])
            .clamp(0.0, self.overflow());
    }

    fn key(&mut self, key: VIRTUAL_KEY, shift: bool) {
        let on_button = self
            .focus
            .is_some_and(|i| matches!(self.items[i].look, Look::Button(_)));
        let forward = if self.model.rtl { -1 } else { 1 };
        match key {
            VK_ESCAPE | VK_BACK if self.page != Page::Main => self.go(Page::Main),
            VK_ESCAPE => self.closed = true,
            VK_TAB => self.move_focus(if shift { -1 } else { 1 }),
            VK_DOWN | VK_UP => {
                let by = if key == VK_DOWN { 1 } else { -1 };
                self.move_focus(by);
                // The buttons are one line.
                while on_button
                    && self
                        .focus
                        .is_some_and(|i| matches!(self.items[i].look, Look::Button(_)))
                {
                    self.move_focus(by);
                }
            }
            VK_RIGHT if on_button => self.move_focus(forward),
            VK_LEFT if on_button => self.move_focus(-forward),
            VK_RETURN | VK_SPACE => {
                if let Some(at) = self.focus {
                    self.choose(at);
                }
            }
            _ => {}
        }
    }

    fn draw(&self) -> Result<()> {
        let tools = &self.tools;
        let area = RECT {
            left: 0,
            top: 0,
            right: self.surface.width() as i32,
            bottom: self.surface.height() as i32,
        };
        // SAFETY: the surface's DC outlives the drawing, which ends with `EndDraw` below.
        unsafe {
            tools.target.BindDC(self.surface.dc(), &area)?;
            tools.target.SetDpi(96.0 * self.scale, 96.0 * self.scale);
            tools.target.BeginDraw();
            tools
                .target
                .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let [r, g, b, a] = if self.glass { TINT } else { SOLID };
            tools.target.Clear(Some(&D2D1_COLOR_F {
                r: r * a,
                g: g * a,
                b: b * a,
                a,
            }));
        }
        let mut drawn = Ok(());
        if let Some(ground) = &self.ground {
            let all = [0.0, 0.0, self.size[0] + 1.0, self.size[1] + 1.0];
            drawn = tools
                .stretch(ground, all, 0.0)
                .and_then(|()| tools.fill(all, 0.0, SHADE));
        }
        for (i, item) in self.items.iter().enumerate() {
            let [_, y, _, h] = self.shown(item);
            // The heading stays while its page scrolls below it.
            if matches!(item.look, Look::Heading(_)) || y + h < 0.0 || y > self.size[1] {
                continue;
            }
            drawn = drawn.and_then(|()| self.draw_item(i, item));
        }
        if let Some((i, item)) = self
            .items
            .iter()
            .enumerate()
            .find(|(_, i)| matches!(i.look, Look::Heading(_)))
        {
            drawn = drawn.and_then(|()| self.draw_item(i, item));
        }
        if drawn.is_ok() && self.overflow() > 0.0 {
            let track = self.size[1] - 2.0 * PAD;
            let bar = (track * self.size[1] / self.content).max(24.0);
            let top = PAD + (track - bar) * self.scroll / self.overflow();
            let x = if self.model.rtl { 2.0 } else { WIDTH - 5.0 };
            drawn = tools.fill([x, top, 3.0, bar], 1.5, FAINT);
        }
        // SAFETY: ends what was begun above, whatever became of the drawing.
        unsafe { tools.target.EndDraw(None, None) }.and(drawn)
    }

    fn draw_item(&self, index: usize, item: &Item) -> Result<()> {
        let tools = &self.tools;
        let rtl = self.model.rtl;
        let area = self.shown(item);
        let [x, y, w, h] = area;
        let lit = self.hover == Some(index);
        let down = lit && self.pressed == Some(index);
        // A part of a row, given from where its text begins.
        let part = |from: f32, width: f32| {
            let left = if rtl { x + w - from - width } else { x + from };
            [left, y, width, h]
        };
        let (start, end) = if rtl {
            (Align::Right, Align::Left)
        } else {
            (Align::Left, Align::Right)
        };
        let words = |weight, align| Style {
            size: 14.0,
            weight,
            align,
            ..Style::default()
        };
        let back = if let Look::Button(_) = item.look {
            let side = 40.0;
            [x + (w - side) / 2.0, y + (h - side) / 2.0, side, side]
        } else {
            [x, y + 1.0, w, h - 2.0]
        };
        if lit {
            tools.fill(back, 5.0, if down { PRESSED } else { HOVER })?;
        }
        if self.focus == Some(index) {
            let brush = tools.brush(TEXT)?;
            let [l, t, bw, bh] = back;
            // SAFETY: drawing on the bound target.
            unsafe {
                tools.target.DrawRoundedRectangle(
                    &rounded([l + 1.0, t + 1.0, bw - 2.0, bh - 2.0], 4.0),
                    &brush,
                    1.5,
                    None,
                );
            }
        }
        let text = PAD - 6.0;
        match &item.look {
            Look::Picture => tools.picture(self.picture.as_ref(), area, 7.0)?,
            Look::Title(title) => {
                let mut style = words(Weight::Semibold, start);
                style.size = 15.0;
                tools.write(title, &style, area, TEXT)?;
            }
            Look::Button(glyph) => {
                let color = match (item.does.is_some(), down) {
                    (false, _) => FAINT,
                    (true, true) => QUIET,
                    (true, false) => TEXT,
                };
                tools.sign(*glyph, area, color)?;
            }
            Look::Row {
                text: name,
                value,
                leads,
                checked,
            } => {
                let end_room = if *leads || *checked { 24.0 } else { 0.0 };
                let room = w - 2.0 * text - end_room;
                let value_room = if value.is_empty() { 0.0 } else { room * 0.42 };
                tools.write(
                    name,
                    &words(Weight::Regular, start),
                    part(text, room - value_room),
                    TEXT,
                )?;
                if !value.is_empty() {
                    let mut style = words(Weight::Regular, end);
                    style.size = 13.0;
                    tools.write(
                        value,
                        &style,
                        part(text + room - value_room, value_room),
                        QUIET,
                    )?;
                }
                if *leads {
                    let icon = if rtl { BACK } else { CHEVRON };
                    tools.icon(icon, 10.0, part(w - text - 14.0, 14.0), QUIET)?;
                } else if *checked {
                    tools.icon(CHECK, 13.0, part(w - text - 16.0, 16.0), TEXT)?;
                }
            }
            Look::Thumb(i) => {
                let [left, ..] = part(text, THUMB[0]);
                let spot = [left, y + (h - THUMB[1]) / 2.0, THUMB[0], THUMB[1]];
                tools.picture(self.thumbs.get(*i).and_then(Option::as_ref), spot, 4.0)?;
                let from = text + THUMB[0] + 12.0;
                if let Some(entry) = self.model.recents.get(*i) {
                    tools.write(
                        &entry.title,
                        &words(Weight::Regular, start),
                        part(from, w - from - text),
                        TEXT,
                    )?;
                }
            }
            Look::Usage(name, value) => {
                for (what, align) in [(name, start), (value, end)] {
                    let mut style = words(Weight::Regular, align);
                    style.size = 13.0;
                    tools.write(what, &style, area, QUIET)?;
                }
            }
            Look::Heading(name) => {
                let icon = if rtl { CHEVRON } else { BACK };
                tools.icon(icon, 11.0, part(text, 14.0), TEXT)?;
                tools.write(
                    name,
                    &words(Weight::Semibold, start),
                    part(text + 24.0, w - text * 2.0 - 24.0),
                    TEXT,
                )?;
            }
            Look::Line => {
                let line = self.scale.recip().max(0.5) * self.scale.round().max(1.0);
                tools.fill([x, (y + h / 2.0).round(), w, line], 0.0, LINE)?;
            }
        }
        Ok(())
    }
}

/// The open panel. Dropping it closes the window and frees everything.
pub(crate) struct TrayPanel {
    hwnd: HWND,
    class: Vec<u16>,
    instance: HINSTANCE,
    state: Box<RefCell<State>>,
}

impl TrayPanel {
    /// Opens the panel at the tray icon, whose place on the screen is `icon`. `frame` is what
    /// the wallpaper shows now, for a sharper picture than its preview.
    ///
    /// # Errors
    /// When Windows refuses the window or the drawing tools.
    pub(crate) fn open(
        model: PanelModel,
        frame: Option<DynamicImage>,
        icon: [i32; 4],
    ) -> Result<Self> {
        let icon = RECT {
            left: icon[0],
            top: icon[1],
            right: icon[2],
            bottom: icon[3],
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi, mut dpi_y) = (96u32, 96u32);
        // SAFETY: out parameters of the right type and size.
        let instance = unsafe {
            let monitor = MonitorFromPoint(
                POINT {
                    x: i32::midpoint(icon.left, icon.right),
                    y: i32::midpoint(icon.top, icon.bottom),
                },
                MONITOR_DEFAULTTONEAREST,
            );
            GetMonitorInfoW(monitor, &mut info).ok()?;
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
            HINSTANCE(GetModuleHandleW(None)?.0)
        };
        let scale = dpi.max(96) as f32 / 96.0;
        let margin = (MARGIN * scale).round() as i32;
        let work = info.rcWork;
        let (items, content) = lay_out(&model, Page::Main);
        let room = ((work.bottom - work.top - 2 * margin) as f32 / scale).max(120.0);
        let size = [WIDTH, content.min(room)];
        let pixels = size.map(|v| (v * scale).round() as i32);
        let home = place(icon, work, pixels, margin);

        let class: Vec<u16> = format!(
            "FrameRustTrayPanel_{}",
            NEXT_CLASS.fetch_add(1, Ordering::Relaxed)
        )
        .encode_utf16()
        .chain(Some(0))
        .collect();
        let mut state = State {
            model,
            page: Page::Main,
            items,
            content,
            scroll: 0.0,
            size,
            home,
            slid: 0,
            scale,
            glass: false,
            hover: None,
            pressed: None,
            focus: None,
            tracking: false,
            closed: false,
            actions: Vec::new(),
            surface: Surface::new(pixels[0] as u32, pixels[1] as u32)?,
            tools: Tools::new()?,
            picture: None,
            ground: None,
            thumbs: Vec::new(),
        };
        state.load_picture(frame);

        // SAFETY: the class name is nul-terminated and lives as long as the window; the window
        // procedure finds the state by a pointer that is set before the window is shown and
        // stays valid until the window is destroyed in `drop`.
        unsafe {
            let atom = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(panel_proc),
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            });
            if atom == 0 {
                return Err(windows::core::Error::from_thread());
            }
            let made = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                home[0],
                home[1] + (SLIDE * scale) as i32,
                pixels[0],
                pixels[1],
                None,
                None,
                Some(instance),
                None,
            );
            let hwnd = match made {
                Ok(hwnd) => hwnd,
                Err(err) => {
                    let _ = UnregisterClassW(PCWSTR(class.as_ptr()), Some(instance));
                    return Err(err);
                }
            };
            state.glass = style_window(hwnd);
            let panel = Self {
                hwnd,
                class,
                instance,
                state: Box::new(RefCell::new(state)),
            };
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                std::ptr::from_ref::<RefCell<State>>(&panel.state) as isize,
            );
            let _ = SetTimer(Some(hwnd), SLIDE_TIMER, 10, None);
            let _ = ShowWindow(hwnd, windows::Win32::UI::WindowsAndMessaging::SW_SHOW);
            // A window that is not in front never hears that the user has turned to another one.
            let _ = SetForegroundWindow(hwnd);
            Ok(panel)
        }
    }

    /// Whether the user has closed it.
    pub(crate) fn is_closed(&self) -> bool {
        self.state.borrow().closed
    }

    pub(crate) fn take_actions(&self) -> Vec<PanelAction> {
        std::mem::take(&mut self.state.borrow_mut().actions)
    }

    /// Shows what has changed.
    pub(crate) fn update(&self, model: PanelModel) {
        let mut state = self.state.borrow_mut();
        if state.model == model {
            return;
        }
        let other_picture = state.model.picture != model.picture;
        if state.model.recents != model.recents {
            state.thumbs.clear();
        }
        state.model = model;
        if other_picture {
            state.load_picture(None);
        }
        state.arrange();
        drop(state);
        repaint(self.hwnd);
    }

    /// Shows a picture of the running wallpaper in place of its preview.
    pub(crate) fn show_frame(&self, frame: DynamicImage) {
        self.state.borrow_mut().load_picture(Some(frame));
        repaint(self.hwnd);
    }
}

impl Drop for TrayPanel {
    fn drop(&mut self) {
        // SAFETY: made in `open` and destroyed once, on the same thread; the state outlives the
        // window, which no longer points to it.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(PCWSTR(self.class.as_ptr()), Some(self.instance));
        }
    }
}

/// Round corners, and blurred glass where Windows has it (11, 22H2 and later); returns whether.
fn style_window(hwnd: HWND) -> bool {
    let set = |attribute, value: u32| {
        // SAFETY: a 4-byte value, read during the call.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                attribute,
                std::ptr::from_ref(&value).cast(),
                size_of::<u32>() as u32,
            )
        }
        .is_ok()
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL(1).0 as u32);
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND);
    set(DWMWA_BORDER_COLOR, 0x0044_4444);
    let everywhere = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    set(DWMWA_SYSTEMBACKDROP_TYPE, DWMSBT_TRANSIENTWINDOW)
        // SAFETY: the margins are read during the call.
        && unsafe { DwmExtendFrameIntoClientArea(hwnd, &everywhere) }.is_ok()
}

fn repaint(hwnd: HWND) {
    // SAFETY: a plain request to paint the window again.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn paint(hwnd: HWND, state: &State) {
    let mut paint = PAINTSTRUCT::default();
    // SAFETY: paired with `EndPaint`; the surface's DC is alive with the state.
    unsafe {
        let dc = BeginPaint(hwnd, &mut paint);
        match state.draw() {
            Ok(()) => {
                let size = state.surface.size();
                let _ = BitBlt(
                    dc,
                    0,
                    0,
                    size.cx,
                    size.cy,
                    Some(state.surface.dc()),
                    0,
                    0,
                    SRCCOPY,
                );
            }
            Err(err) => tracing::warn!("could not draw the tray panel: {err}"),
        }
        let _ = EndPaint(hwnd, &paint);
    }
}

unsafe extern "system" fn panel_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: null or the state of the `TrayPanel` that owns this window; see `open` and `drop`.
    let cell =
        unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<State>).as_ref() };
    // Windows may call again from inside a call made while the state is in use.
    if let Some(cell) = cell
        && let Ok(mut state) = cell.try_borrow_mut()
        && let Some(done) = handle(hwnd, msg, wparam, lparam, &mut state)
    {
        let hide = state.closed;
        drop(state);
        if hide {
            // SAFETY: hides a window of this thread; the owner drops it on its next round.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        return done;
    }
    // SAFETY: the default handling.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state: &mut State,
) -> Option<LRESULT> {
    let mouse = |state: &State| {
        let x = f32::from((lparam.0 & 0xFFFF) as u16 as i16);
        let y = f32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
        state.item_at(x / state.scale, y / state.scale)
    };
    match msg {
        WM_PAINT => paint(hwnd, state),
        WM_ERASEBKGND => return Some(LRESULT(1)),
        WM_TIMER if wparam.0 == SLIDE_TIMER => {
            state.slid += 1;
            let left = 1.0 - (state.slid as f32 / SLIDE_STEPS as f32).min(1.0);
            let off = (SLIDE * state.scale * left * left * left).round() as i32;
            // SAFETY: moves and times a window of this thread.
            unsafe {
                if state.slid >= SLIDE_STEPS {
                    let _ = KillTimer(Some(hwnd), SLIDE_TIMER);
                }
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    state.home[0],
                    state.home[1] + off,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE => state.closed = true,
        WM_CLOSE => state.closed = true,
        WM_MOUSEMOVE => {
            if !state.tracking {
                state.tracking = true;
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: a filled structure, read during the call.
                unsafe {
                    let _ = TrackMouseEvent(&mut track);
                }
            }
            let at = mouse(state);
            if state.hover != at {
                state.hover = at;
                state.focus = None;
                repaint(hwnd);
            }
        }
        WM_MOUSELEAVE => {
            state.tracking = false;
            (state.hover, state.pressed) = (None, None);
            repaint(hwnd);
        }
        WM_LBUTTONDOWN => {
            state.pressed = mouse(state);
            state.hover = state.pressed;
            repaint(hwnd);
        }
        WM_LBUTTONUP => {
            let at = mouse(state);
            if let Some(i) = state.pressed.take().filter(|p| at == Some(*p)) {
                state.choose(i);
            }
            repaint(hwnd);
        }
        WM_MOUSEWHEEL => {
            let turned = f32::from(((wparam.0 >> 16) & 0xFFFF) as u16 as i16) / 120.0;
            let to = (state.scroll - turned * THUMB_ROW_H).clamp(0.0, state.overflow());
            if (to - state.scroll).abs() > f32::EPSILON {
                state.scroll = to;
                state.hover = None;
                repaint(hwnd);
            }
        }
        WM_KEYDOWN => {
            // SAFETY: a plain question about the keyboard.
            let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
            state.key(VIRTUAL_KEY(wparam.0 as u16), shift);
            repaint(hwnd);
        }
        _ => return None,
    }
    Some(LRESULT(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> PanelModel {
        PanelModel {
            title: "Sea".into(),
            playing: true,
            speed: Some(1.0),
            recents: vec![PanelEntry {
                title: "Hills".into(),
                picture: None,
            }],
            playlists: vec![("Evening".into(), true)],
            ..PanelModel::default()
        }
    }

    #[test]
    fn a_text_runs_as_its_first_letter_does() {
        assert!(directed("فتح frame-rust").starts_with('\u{202B}'));
        assert!(directed("[One] مرحبا").starts_with('\u{202A}'));
        assert!(directed("1×").starts_with('\u{202A}'));
    }

    fn acts(items: &[Item]) -> Vec<Does> {
        items.iter().filter_map(|i| i.does).collect()
    }

    #[test]
    fn the_main_page_offers_only_what_there_is() {
        let (items, full) = lay_out(&model(), Page::Main);
        let all = acts(&items);
        for page in [Page::Speed, Page::Recents, Page::Playlists] {
            assert!(all.contains(&Does::Go(page)));
        }
        let (items, small) = lay_out(&PanelModel::default(), Page::Main);
        let few = acts(&items);
        assert!(!few.iter().any(|d| matches!(d, Does::Go(_))));
        assert!(!few.contains(&Does::Act(PanelAction::TogglePause)));
        assert!(!few.contains(&Does::Act(PanelAction::Previous)));
        assert!(few.contains(&Does::Act(PanelAction::OpenApp)));
        assert!(few.contains(&Does::Act(PanelAction::Exit)));
        assert!(small < full);
    }

    #[test]
    fn what_cannot_be_read_is_a_dash() {
        let model = PanelModel {
            cpu: Some(0.74),
            memory: Some(107.4),
            gpu_memory: Some(908.6),
            ..model()
        };
        let (items, _) = lay_out(&model, Page::Main);
        let usage: Vec<_> = items
            .iter()
            .filter_map(|i| match &i.look {
                Look::Usage(name, value) => Some((name.as_str(), value.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            usage,
            [
                ("CPU", "0.7 %"),
                ("RAM", "107 MB"),
                ("GPU", "–"),
                ("VRAM", "909 MB"),
            ]
        );
    }

    #[test]
    fn nothing_overlaps_and_all_lies_within_the_width() {
        for page in [Page::Main, Page::Speed, Page::Recents, Page::Playlists] {
            let (items, height) = lay_out(&model(), page);
            for (i, a) in items.iter().enumerate() {
                let [x, y, w, h] = a.area;
                assert!(x >= 0.0 && x + w <= WIDTH && y >= 0.0 && y + h <= height);
                for b in &items[i + 1..] {
                    let [bx, by, bw, bh] = b.area;
                    let apart = x + w <= bx + 0.01
                        || bx + bw <= x + 0.01
                        || y + h <= by + 0.01
                        || by + bh <= y + 0.01;
                    assert!(apart, "{a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn the_panel_stands_beside_the_taskbar_wherever_it_is() {
        let rect = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let size = [300, 500];
        // At the bottom, with the icon near the corner.
        let at = place(
            rect(1800, 1045, 1824, 1075),
            rect(0, 0, 1920, 1040),
            size,
            12,
        );
        assert_eq!(at, [1608, 528]);
        // At the top.
        let at = place(rect(1500, 5, 1524, 35), rect(0, 40, 1920, 1080), size, 12);
        assert_eq!(at, [1362, 52]);
        // One that hides itself leaves the whole screen; the icon must not be covered.
        let at = place(
            rect(1500, 1045, 1524, 1075),
            rect(0, 0, 1920, 1080),
            size,
            12,
        );
        assert_eq!(at, [1362, 533]);
        // On the left, on a display left of the first.
        let at = place(
            rect(-1920, 1000, -1880, 1030),
            rect(-1880, 0, 0, 1080),
            size,
            12,
        );
        assert_eq!(at, [-1868, 488]);
    }
}
