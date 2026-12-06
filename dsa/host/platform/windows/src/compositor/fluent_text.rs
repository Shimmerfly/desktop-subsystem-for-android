//! Text and icon glyphs as coverage masks: one byte per pixel, 255 where the text covers the
//! pixel fully, which a surface then blends in the color the text is drawn in.
//!
//! DirectWrite lays the text out and Direct2D rasterizes it, as WinUI's text is: subpixel
//! positioning, grayscale antialiasing with DirectWrite's gamma and contrast for the text's
//! own color ([`Font::ink`]), Segoe UI Variable with its optical size following the font size
//! (as XAML's automatic font axes set it), and DirectWrite's font fallback for Hangul, Han,
//! Arabic and every other script the face lacks. The sizes are in device-independent pixels
//! and drawn at the monitor's DPI, so a 14 px label at 150% is a 14 px label drawn 1.5 times
//! as large, with the optical size of 14 px, as WinUI draws it.
//!
//! The factories and the render target are made on first use on a thread and kept for that
//! thread until [`release`]: a menu measures and draws dozens of strings as it opens, and
//! each would otherwise make its own. The surfaces that draw text call [`release`] when they
//! close, so nothing stays allocated while no menu or dialog is open. Where DirectWrite cannot
//! be used, GDI draws the text as before.

use std::cell::RefCell;

use dsa_host_core::widget_windows::px_of_dip;

use super::Argb;

/// The faces text is written in, the first one installed winning: Segoe UI Variable at
/// its text size, as WinUI's controls use, then Segoe UI, which Windows 10 has.
pub const TEXT_FACES: [&str; 2] = ["Segoe UI Variable Text", "Segoe UI"];

/// The faces of the icon glyphs: Segoe Fluent Icons on Windows 11, Segoe MDL2 Assets
/// before it. Both put the same glyphs at the same code points.
pub const ICON_FACES: [&str; 2] = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];

/// The faces of a title: Segoe UI Variable at its display size, then Segoe UI.
pub const TITLE_FACES: [&str; 2] = ["Segoe UI Variable Display", "Segoe UI"];

/// The weights text is drawn at: WinUI's body text, and its titles' semibold.
pub const REGULAR: i32 = 400;
pub const SEMIBOLD: i32 = 600;

/// The variable family DirectWrite offers under its typographic model, which takes the
/// weight and the optical size as axes rather than as named faces.
const VARIABLE_FAMILY: &str = "Segoe UI Variable";

/// Where text sits in its box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// At the left, vertically centred, cut with an ellipsis where it runs past the box.
    Left,
    /// In the middle both ways, as a glyph is.
    Center,
    /// At the left, its line from the top of the box, cut where it runs past the box with no
    /// ellipsis: a WinUI `TextBlock` in its content area, as a menu item places its label
    /// (`MenuFlyoutItemTextTrimming` is `Clip`).
    Top,
}

/// A font to measure and draw text in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Font<'a> {
    /// The faces to use, the first one installed winning.
    pub faces: &'a [&'a str],
    /// The em size in device-independent pixels, as WinUI gives font sizes.
    pub size: u32,
    pub weight: i32,
    /// The DPI of the monitor the text is drawn for.
    pub dpi: u32,
    /// The color the text is drawn in. DirectWrite's antialiasing makes light text on dark
    /// and dark text on light equally crisp, which needs to know which one it draws; only
    /// the color's red, green and blue count.
    pub ink: Argb,
}

impl<'a> Font<'a> {
    /// `faces` at `size` device-independent pixels on a monitor of `dpi`, regular, in black.
    pub fn new(faces: &'a [&'a str], size: u32, dpi: u32) -> Font<'a> {
        Font {
            faces,
            size,
            weight: REGULAR,
            dpi,
            ink: 0xFF00_0000,
        }
    }

    pub fn weight(self, weight: i32) -> Font<'a> {
        Font { weight, ..self }
    }

    pub fn ink(self, ink: Argb) -> Font<'a> {
        Font { ink, ..self }
    }

    /// The em size in the monitor's pixels.
    pub fn em(&self) -> i32 {
        px_of_dip(self.size, self.dpi).max(1)
    }

    /// How many of the monitor's pixels one device-independent pixel is.
    fn scale(&self) -> f32 {
        self.dpi.max(1) as f32 / 96.0
    }
}

/// How wide `text` is in `font`, in the monitor's pixels, trailing spaces included.
pub fn measure(text: &str, font: &Font<'_>) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    direct::with(|engine| engine.measure(&units, font).ok())
        .unwrap_or_else(|| gdi::measure(&units, font))
}

/// How high a line of `font` is, in the monitor's pixels: what a `TextBlock` of one line
/// takes.
pub fn line_height(font: &Font<'_>) -> i32 {
    let units: Vec<u16> = "Ag".encode_utf16().collect();
    direct::with(|engine| engine.line_height(&units, font).ok())
        .unwrap_or_else(|| gdi::line_height(font))
}

/// `text` in `font`, in a box of `size` pixels placed as `align` says, as a coverage mask of
/// the box's size. None when there is nothing to draw or neither DirectWrite nor GDI can draw
/// it.
pub fn mask(text: &str, font: &Font<'_>, size: (usize, usize), align: Align) -> Option<Vec<u8>> {
    if text.trim().is_empty() || size.0 == 0 || size.1 == 0 {
        return None;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    direct::with(|engine| engine.mask(&units, font, size, align).ok())
        .or_else(|| gdi::mask(&units, font, size, align))
}

/// Frees what DirectWrite and Direct2D hold for this thread: the factories, the render
/// target and the bitmap text is drawn into. The next text made on the thread makes them
/// again.
pub fn release() {
    direct::release();
}

/// DirectWrite and Direct2D.
mod direct {
    use super::*;

    use windows::core::{Interface, BOOL, PCWSTR};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, D2D1_DRAW_TEXT_OPTIONS_NONE,
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
        D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    };
    use windows::Win32::Graphics::DirectWrite::{
        DWriteCreateFactory, IDWriteFactory, IDWriteFactory6, IDWriteFontCollection,
        IDWriteFontCollection2, IDWriteTextFormat, IDWriteTextLayout, IDWriteTextLayout4,
        DWRITE_AUTOMATIC_FONT_AXES_OPTICAL_SIZE, DWRITE_FACTORY_TYPE_SHARED,
        DWRITE_FONT_AXIS_TAG_WEIGHT, DWRITE_FONT_AXIS_VALUE, DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC,
        DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
        DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
        DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
        DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Gdi::HDC as WinHdc;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, SelectObject,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    };

    type Result<T> = windows::core::Result<T>;

    /// A memory DC with a 32-bit bitmap selected into it, which Direct2D draws into.
    struct Surface {
        dc: HDC,
        bitmap: HBITMAP,
        old: HGDIOBJ,
        bits: *mut u8,
        width: usize,
        height: usize,
    }

    impl Surface {
        fn new(width: usize, height: usize) -> Option<Surface> {
            // SAFETY: a memory DC and a DIB section made here and freed by `Drop`.
            unsafe {
                let dc = CreateCompatibleDC(std::ptr::null_mut());
                if dc.is_null() {
                    return None;
                }
                let mut info: BITMAPINFO = std::mem::zeroed();
                info.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    // Negative: the rows come top first.
                    biHeight: -(height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..std::mem::zeroed()
                };
                let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
                let bitmap = CreateDIBSection(
                    dc,
                    &info,
                    DIB_RGB_COLORS,
                    &mut bits,
                    std::ptr::null_mut(),
                    0,
                );
                if bitmap.is_null() || bits.is_null() {
                    if !bitmap.is_null() {
                        DeleteObject(bitmap);
                    }
                    DeleteDC(dc);
                    return None;
                }
                let old = SelectObject(dc, bitmap);
                Some(Surface {
                    dc,
                    bitmap,
                    old,
                    bits: bits.cast(),
                    width,
                    height,
                })
            }
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            // SAFETY: the DC and bitmap this surface made, freed once.
            unsafe {
                SelectObject(self.dc, self.old);
                DeleteObject(self.bitmap);
                DeleteDC(self.dc);
            }
        }
    }

    /// What one thread draws text with.
    pub(super) struct Engine {
        write: IDWriteFactory,
        system: IDWriteFontCollection,
        /// The typographic model's factory and collection (Windows 10 1803 and later), which
        /// has Segoe UI Variable as one family with weight and optical size axes.
        typographic: Option<(IDWriteFactory6, IDWriteFontCollection2)>,
        target: ID2D1DCRenderTarget,
        locale: Vec<u16>,
        surface: Option<Surface>,
    }

    thread_local! {
        static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    }

    /// Runs `f` on this thread's engine, making it first. None when it cannot be made, or
    /// is already in use further up this thread's stack.
    pub(super) fn with<R>(f: impl FnOnce(&mut Engine) -> Option<R>) -> Option<R> {
        ENGINE.with(|engine| {
            let mut engine = engine.try_borrow_mut().ok()?;
            if engine.is_none() {
                *engine = Engine::new().ok();
            }
            f(engine.as_mut()?)
        })
    }

    pub(super) fn release() {
        ENGINE.with(|engine| {
            if let Ok(mut engine) = engine.try_borrow_mut() {
                *engine = None;
            }
        });
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn has_family(fonts: &IDWriteFontCollection, family: &[u16]) -> bool {
        let (mut index, mut exists) = (0u32, BOOL(0));
        // SAFETY: a NUL-terminated name and two outputs, all outliving the call.
        unsafe { fonts.FindFamilyName(PCWSTR(family.as_ptr()), &mut index, &mut exists) }.is_ok()
            && exists.as_bool()
    }

    /// The user's locale, which picks among the fallback faces of a script several
    /// languages write (Han, as Japanese or Chinese).
    fn user_locale() -> Vec<u16> {
        let mut name = [0u16; 85];
        // SAFETY: a buffer of the length it says.
        let length = unsafe { windows::Win32::Globalization::GetUserDefaultLocaleName(&mut name) };
        if length > 1 {
            name[..length as usize].to_vec()
        } else {
            wide("en-us")
        }
    }

    impl Engine {
        fn new() -> Result<Engine> {
            // SAFETY: plain COM factories; every call takes values that outlive it.
            unsafe {
                let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
                let mut system: Option<IDWriteFontCollection> = None;
                write.GetSystemFontCollection(&mut system, false)?;
                let system = system.ok_or_else(windows::core::Error::empty)?;
                let typographic = write.cast::<IDWriteFactory6>().ok().and_then(|six| {
                    let fonts = six
                        .GetSystemFontCollection(false, DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC)
                        .ok()?;
                    has_family(&fonts.cast().ok()?, &wide(VARIABLE_FAMILY)).then_some((six, fonts))
                });
                let factory: ID2D1Factory =
                    D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
                // Software: a few lines of text need no Direct3D device, which would cost
                // megabytes for as long as it is held.
                let properties = D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    usage: D2D1_RENDER_TARGET_USAGE_NONE,
                    minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
                };
                let target = factory.CreateDCRenderTarget(&properties)?;
                Ok(Engine {
                    write,
                    system,
                    typographic,
                    target,
                    locale: user_locale(),
                    surface: None,
                })
            }
        }

        /// The format of `font`: Segoe UI Variable's typographic family at the font's weight
        /// where it is installed and the font asks for it, else the first face of `font`
        /// installed.
        fn format(&self, font: &Font<'_>) -> Result<IDWriteTextFormat> {
            let size = font.size.max(1) as f32;
            let locale = PCWSTR(self.locale.as_ptr());
            let variable = font
                .faces
                .first()
                .is_some_and(|face| face.starts_with(VARIABLE_FAMILY));
            // SAFETY: NUL-terminated names and values that outlive each call.
            unsafe {
                if let (true, Some((six, fonts))) = (variable, &self.typographic) {
                    let family = wide(VARIABLE_FAMILY);
                    let axes = [DWRITE_FONT_AXIS_VALUE {
                        axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT,
                        value: font.weight as f32,
                    }];
                    let format =
                        six.CreateTextFormat(PCWSTR(family.as_ptr()), fonts, &axes, size, locale)?;
                    return format.cast();
                }
                let face = font
                    .faces
                    .iter()
                    .map(|face| wide(face))
                    .find(|face| has_family(&self.system, face))
                    .ok_or_else(windows::core::Error::empty)?;
                self.write.CreateTextFormat(
                    PCWSTR(face.as_ptr()),
                    &self.system,
                    DWRITE_FONT_WEIGHT(font.weight),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    locale,
                )
            }
        }

        /// `text` laid out in `font` in a box of `width` by `height` device-independent
        /// pixels, placed as `align` says.
        fn layout(
            &self,
            text: &[u16],
            font: &Font<'_>,
            (width, height): (f32, f32),
            align: Align,
        ) -> Result<IDWriteTextLayout> {
            let format = self.format(font)?;
            // SAFETY: COM calls on objects made here, with values that outlive them.
            unsafe {
                format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                format.SetTextAlignment(match align {
                    Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                    Align::Left | Align::Top => DWRITE_TEXT_ALIGNMENT_LEADING,
                })?;
                format.SetParagraphAlignment(match align {
                    Align::Top => DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                    Align::Left | Align::Center => DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                })?;
                if align == Align::Left {
                    let ellipsis = self.write.CreateEllipsisTrimmingSign(&format)?;
                    let trimming = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    format.SetTrimming(&trimming, &ellipsis)?;
                }
                let layout = self.write.CreateTextLayout(text, &format, width, height)?;
                // The optical size follows the font size, as XAML's text sets it.
                if let Ok(four) = layout.cast::<IDWriteTextLayout4>() {
                    let _ = four.SetAutomaticFontAxes(DWRITE_AUTOMATIC_FONT_AXES_OPTICAL_SIZE);
                }
                Ok(layout)
            }
        }

        fn metrics(&self, text: &[u16], font: &Font<'_>) -> Result<DWRITE_TEXT_METRICS> {
            let layout = self.layout(text, font, (1.0e6, 1.0e6), Align::Top)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            // SAFETY: a structure to fill, outliving the call.
            unsafe { layout.GetMetrics(&mut metrics)? };
            Ok(metrics)
        }

        pub(super) fn measure(&self, text: &[u16], font: &Font<'_>) -> Result<i32> {
            let metrics = self.metrics(text, font)?;
            Ok((metrics.widthIncludingTrailingWhitespace * font.scale()).ceil() as i32)
        }

        pub(super) fn line_height(&self, text: &[u16], font: &Font<'_>) -> Result<i32> {
            let metrics = self.metrics(text, font)?;
            Ok((metrics.height * font.scale()).round() as i32)
        }

        /// A surface at least `width` by `height`, kept for the next text.
        fn surface(&mut self, width: usize, height: usize) -> Option<&Surface> {
            let fits = self
                .surface
                .as_ref()
                .is_some_and(|s| s.width >= width && s.height >= height);
            if !fits {
                let (old_w, old_h) = self
                    .surface
                    .as_ref()
                    .map_or((0, 0), |s| (s.width, s.height));
                self.surface = None;
                self.surface = Surface::new(width.max(old_w), height.max(old_h));
            }
            self.surface.as_ref()
        }

        pub(super) fn mask(
            &mut self,
            text: &[u16],
            font: &Font<'_>,
            (width, height): (usize, usize),
            align: Align,
        ) -> Result<Vec<u8>> {
            let scale = font.scale();
            let layout = self.layout(
                text,
                font,
                (width as f32 / scale, height as f32 / scale),
                align,
            )?;
            let target = self.target.clone();
            let surface = self
                .surface(width, height)
                .ok_or_else(windows::core::Error::empty)?;
            let (dc, bits, stride) = (surface.dc, surface.bits, surface.width);
            let ink = |shift: u32| ((font.ink >> shift) & 0xff) as f32 / 255.0;
            let color = D2D1_COLOR_F {
                r: ink(16),
                g: ink(8),
                b: ink(0),
                a: 1.0,
            };
            let bounds = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };
            // SAFETY: the render target draws into this thread's surface, which outlives the
            // drawing; its pixels are read only after GDI has flushed them.
            unsafe {
                target.BindDC(WinHdc(dc), &bounds)?;
                // One unit is a device-independent pixel: the layout is at WinUI's sizes,
                // drawn at the monitor's scale.
                target.SetDpi(font.dpi.max(1) as f32, font.dpi.max(1) as f32);
                let brush = target.CreateSolidColorBrush(&color, None)?;
                target.BeginDraw();
                target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                target.Clear(Some(&D2D1_COLOR_F::default()));
                target.DrawTextLayout(
                    windows_numerics::Vector2 { X: 0.0, Y: 0.0 },
                    &layout,
                    &brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                target.EndDraw(None, None)?;
                GdiFlush();
                let mut mask = Vec::with_capacity(width * height);
                for row in 0..height {
                    let line = std::slice::from_raw_parts(bits.add(row * stride * 4), width * 4);
                    mask.extend(line.chunks_exact(4).map(|pixel| pixel[3]));
                }
                Ok(mask)
            }
        }
    }
}

/// GDI, for where DirectWrite cannot be used. GDI writes no alpha, so the text is drawn white
/// on black and each pixel's brightness is its coverage.
mod gdi {
    use super::*;

    use windows_sys::Win32::Foundation::{RECT, SIZE};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontIndirectW, DeleteDC, DeleteObject,
        DrawTextW, GdiFlush, GetTextExtentPoint32W, GetTextFaceW, GetTextMetricsW, SelectObject,
        SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
        DT_SINGLELINE, DT_TOP, DT_VCENTER, HDC, HFONT, LOGFONTW, TEXTMETRICW, TRANSPARENT,
    };

    /// The first face of `font` that is installed, selected into nothing; the last one when
    /// none is. Null when GDI could make none.
    unsafe fn make(dc: HDC, font: &Font<'_>) -> HFONT {
        let faces = font.faces;
        for (index, face) in faces.iter().enumerate() {
            let mut logical: LOGFONTW = std::mem::zeroed();
            // A negative height is the em size, as WinUI gives font sizes.
            logical.lfHeight = -font.em();
            logical.lfWeight = font.weight;
            logical.lfCharSet = DEFAULT_CHARSET as _;
            // Gray antialiasing: the text is drawn as coverage.
            logical.lfQuality = ANTIALIASED_QUALITY as _;
            let units = face.encode_utf16().take(31);
            for (slot, unit) in logical.lfFaceName.iter_mut().zip(units) {
                *slot = unit;
            }
            let handle = CreateFontIndirectW(&logical);
            if handle.is_null() {
                continue;
            }
            if index == faces.len() - 1 {
                return handle;
            }
            // GDI makes a font of another face when the one asked for is not installed.
            let old = SelectObject(dc, handle);
            let mut got = [0u16; 32];
            let length = GetTextFaceW(dc, 32, got.as_mut_ptr()).max(0) as usize;
            SelectObject(dc, old);
            let got = String::from_utf16_lossy(&got[..length.min(got.len())]);
            if got.trim_end_matches('\0').eq_ignore_ascii_case(face) {
                return handle;
            }
            DeleteObject(handle);
        }
        std::ptr::null_mut()
    }

    /// Runs `f` with a memory DC that has `font` selected.
    fn with_font<R>(font: &Font<'_>, f: impl FnOnce(HDC) -> R) -> Option<R> {
        // SAFETY: a memory DC and a font made, used and freed here.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let handle = make(dc, font);
            let old = (!handle.is_null()).then(|| SelectObject(dc, handle));
            let out = f(dc);
            if let Some(old) = old {
                SelectObject(dc, old);
                DeleteObject(handle);
            }
            DeleteDC(dc);
            Some(out)
        }
    }

    pub(super) fn measure(units: &[u16], font: &Font<'_>) -> i32 {
        with_font(font, |dc| {
            let mut size = SIZE { cx: 0, cy: 0 };
            // SAFETY: the string outlives the call that reads it.
            unsafe { GetTextExtentPoint32W(dc, units.as_ptr(), units.len() as i32, &mut size) };
            size.cx.max(0)
        })
        .unwrap_or(0)
    }

    pub(super) fn line_height(font: &Font<'_>) -> i32 {
        with_font(font, |dc| {
            // SAFETY: a structure to fill.
            let mut metrics: TEXTMETRICW = unsafe { std::mem::zeroed() };
            unsafe { GetTextMetricsW(dc, &mut metrics) };
            metrics.tmHeight.max(0)
        })
        .unwrap_or(0)
    }

    pub(super) fn mask(
        units: &[u16],
        font: &Font<'_>,
        size: (usize, usize),
        align: Align,
    ) -> Option<Vec<u8>> {
        let (width, height) = (size.0 as i32, size.1 as i32);
        // SAFETY: a memory DC, a DIB section and a font made, used and freed here; the DIB's
        // bits are read only while it is alive, and the string outlives the call.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return None;
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative: the rows come top first.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                dc,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if bitmap.is_null() || bits.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
                return None;
            }
            let old_bitmap = SelectObject(dc, bitmap);
            let handle = make(dc, font);
            let old_font = (!handle.is_null()).then(|| SelectObject(dc, handle));
            SetBkMode(dc, TRANSPARENT as _);
            SetTextColor(dc, 0x00FF_FFFF);
            let mut units = units.to_vec();
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            let placement = match align {
                Align::Left => DT_LEFT | DT_VCENTER | DT_END_ELLIPSIS,
                Align::Center => DT_CENTER | DT_VCENTER,
                Align::Top => DT_LEFT | DT_TOP,
            };
            DrawTextW(
                dc,
                units.as_mut_ptr(),
                units.len() as i32,
                &mut rect,
                placement | DT_SINGLELINE | DT_NOPREFIX,
            );
            GdiFlush();
            let pixels =
                std::slice::from_raw_parts(bits as *const u8, (width * height * 4) as usize);
            let mask = pixels
                .chunks_exact(4)
                .map(|pixel| pixel[0].max(pixel[1]).max(pixel[2]))
                .collect();
            if let Some(old) = old_font {
                SelectObject(dc, old);
                DeleteObject(handle);
            }
            SelectObject(dc, old_bitmap);
            DeleteObject(bitmap);
            DeleteDC(dc);
            Some(mask)
        }
    }
}
