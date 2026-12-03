//! The pictures of a widget window, drawn on the CPU as premultiplied BGRA rows (the layout of
//! a Wayland `ARGB8888` buffer, an X11 32-bit image and a little-endian `CGImage` with its
//! alpha first): the widget's image at its own size, never scaled, and a widget being edited:
//! its image just where it was, at its own size and in its own colors, with nothing under it
//! and no shadow, inside a frame a little outside its edges. The frame is four white corner
//! brackets with rounded ends, bent at the widget's corners, joined by thin see-through white
//! lines along its edges, as a phone's home screen frames a widget it picked up.
//!
//! Every host draws these pictures here, in the colors its desktop gives ([`Look`]): Windows,
//! Linux and macOS alike, so the frame looks the same on each.

use super::geometry::{
    corner_radius, edit_layout, px_of_dip, unscaled_at, EditLayout, FRAME_OUTLINE_DIP,
};

/// A color as `0xAARRGGBB`, its alpha not premultiplied.
pub type Argb = u32;

/// An image: `width` by `height` premultiplied BGRA pixels, rows from the top.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Image {
    /// An image of straight RGBA pixels (as PNG decodes them), premultiplied into BGRA.
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8]) -> Image {
        let mut pixels = Vec::with_capacity(rgba.len());
        for pixel in rgba.chunks_exact(4) {
            let alpha = u32::from(pixel[3]);
            let times = |channel: u8| ((u32::from(channel) * alpha + 127) / 255) as u8;
            pixels.extend_from_slice(&[
                times(pixel[2]),
                times(pixel[1]),
                times(pixel[0]),
                pixel[3],
            ]);
        }
        Image {
            width,
            height,
            pixels,
        }
    }
}

/// The colors of a widget being edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    /// The desktop's accent: the ring around the part of the widget's card the keyboard is on.
    /// The frame itself never takes it.
    pub accent: Argb,
    /// The four corner brackets of the frame: opaque white.
    pub bracket: Argb,
    /// The thin lines that join the brackets along the edges: white at 45 %.
    pub line: Argb,
    /// The faintest dark edge, black at 15 %, along the outer side of the brackets and the
    /// lines only, so the white frame still shows where the wallpaper under it is white.
    pub outline: Argb,
}

impl Look {
    /// The look on a dark or light desktop with `accent`, or `fallback` when the desktop names
    /// none (an accent of 0, or with no alpha).
    pub fn with_default_accent(dark: bool, accent: Argb, fallback: Argb) -> Look {
        Look::new(dark, if accent >> 24 == 0 { fallback } else { accent })
    }

    /// The look on a light or a dark desktop, with `accent` its accent color. The frame is the
    /// same on both: white, as a phone draws it over any wallpaper, with the faint edge that
    /// keeps it visible on white.
    pub fn new(dark: bool, accent: Argb) -> Look {
        let _ = dark;
        Look {
            accent,
            bracket: 0xFFFF_FFFF,
            line: 0x73FF_FFFF,
            outline: 0x2600_0000,
        }
    }

    /// The look `amount` (0 to 1) of the way in, as the frame fades in when the edit starts:
    /// the brackets, the lines and their edge at that much of their alpha.
    pub fn faded(self, amount: f32) -> Look {
        let amount = amount.clamp(0.0, 1.0);
        let fade = |argb: Argb| {
            let alpha = ((argb >> 24) as f32 * amount).round() as u32;
            (alpha.min(255) << 24) | (argb & 0x00FF_FFFF)
        };
        Look {
            accent: self.accent,
            bracket: fade(self.bracket),
            line: fade(self.line),
            outline: fade(self.outline),
        }
    }

    /// The look under a high contrast theme: the brackets, the lines and the keyboard's ring
    /// in the theme's `highlight`, with nothing see-through and no dark edge.
    pub fn contrast(highlight: Argb) -> Look {
        let solid = highlight | 0xFF00_0000;
        Look {
            accent: solid,
            bracket: solid,
            line: solid,
            outline: 0,
        }
    }
}

/// A canvas over premultiplied BGRA rows.
pub struct Canvas<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: &'a mut [u8],
}

/// How far the point (`px`, `py`) is outside the rectangle at `x`, `y` of `w` by `h` with its
/// corners rounded to `r`: negative inside.
pub fn rounded_distance(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let qx = (px - cx).abs() - (w / 2.0 - r);
    let qy = (py - cy).abs() - (h / 2.0 - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

impl Canvas<'_> {
    /// Lays `color` over the pixel at `x`, `y`, covering `coverage` (0 to 1) of it.
    pub fn blend(&mut self, x: usize, y: usize, color: Argb, coverage: f32) {
        let alpha = (color >> 24) as f32 / 255.0 * coverage.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            return;
        }
        let at = (y * self.width + x) * 4;
        let Some(pixel) = self.pixels.get_mut(at..at + 4) else {
            return;
        };
        let channel = |shift: u32| ((color >> shift) & 0xff) as f32 * alpha;
        let top = [channel(0), channel(8), channel(16), alpha * 255.0];
        let keep = 1.0 - alpha;
        for (out, over) in pixel.iter_mut().zip(top) {
            *out = (f32::from(*out) * keep + over).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// The pixels a shape at `x`, `y` of `w` by `h`, grown by `grow`, may touch.
    fn span(&self, x: f32, y: f32, w: f32, h: f32, grow: f32) -> (usize, usize, usize, usize) {
        let left = (x - grow).floor().max(0.0) as usize;
        let top = (y - grow).floor().max(0.0) as usize;
        let right = ((x + w + grow).ceil().max(0.0) as usize).min(self.width);
        let bottom = ((y + h + grow).ceil().max(0.0) as usize).min(self.height);
        (left, top, right, bottom)
    }

    /// Fills the rectangle at `x`, `y` of `w` by `h` with its corners rounded to `radius`,
    /// its edge smoothed over a pixel.
    pub fn fill_rounded(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Argb) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let (left, top, right, bottom) = self.span(x, y, w, h, 1.0);
        for py in top..bottom {
            for px in left..right {
                let d = rounded_distance(px as f32 + 0.5, py as f32 + 0.5, x, y, w, h, radius);
                let coverage = (0.5 - d).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    self.blend(px, py, color, coverage);
                }
            }
        }
    }

    /// Strokes the edge of the rectangle `rect` (left, top, width and height) with its corners
    /// rounded to `radius`, `thickness` wide, inside it.
    pub fn stroke_rounded(
        &mut self,
        rect: (f32, f32, f32, f32),
        radius: f32,
        thickness: f32,
        color: Argb,
    ) {
        let (x, y, w, h) = rect;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let (left, top, right, bottom) = self.span(x, y, w, h, 1.0);
        let (ix, iy, iw, ih) = (
            x + thickness,
            y + thickness,
            w - 2.0 * thickness,
            h - 2.0 * thickness,
        );
        let inner_radius = (radius - thickness).max(0.0);
        for py in top..bottom {
            for px in left..right {
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let outer = (0.5 - rounded_distance(cx, cy, x, y, w, h, radius)).clamp(0.0, 1.0);
                let inner = if iw > 0.0 && ih > 0.0 {
                    (0.5 - rounded_distance(cx, cy, ix, iy, iw, ih, inner_radius)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let coverage = (outer - inner).max(0.0);
                if coverage > 0.0 {
                    self.blend(px, py, color, coverage);
                }
            }
        }
    }

    /// Lays `image` over the canvas with its top left corner at `x`, `y`.
    pub fn draw_image(&mut self, image: &Image, x: i32, y: i32) {
        let (iw, ih) = (image.width as usize, image.height as usize);
        for row in 0..ih {
            let ty = y + row as i32;
            if ty < 0 || ty as usize >= self.height {
                continue;
            }
            for column in 0..iw {
                let tx = x + column as i32;
                if tx < 0 || tx as usize >= self.width {
                    continue;
                }
                let from = (row * iw + column) * 4;
                let Some(source) = image.pixels.get(from..from + 4) else {
                    continue;
                };
                let to = (ty as usize * self.width + tx as usize) * 4;
                let keep = 255 - u32::from(source[3]);
                for (out, over) in self.pixels[to..to + 4].iter_mut().zip(source) {
                    let under = u32::from(*out) * keep / 255;
                    *out = (u32::from(*over) + under).min(255) as u8;
                }
            }
        }
    }
}

/// Draws the frame of a widget being edited laid out as `layout` on a monitor of `dpi`: the
/// four corner brackets ([`EditLayout::thick`] wide), bent at the corners with `radius` (at
/// most half an arm, so each arm keeps a straight part), and the thin lines
/// ([`EditLayout::thin`] wide) between them along the edges. A bracket's arms end in round
/// caps. Only along the outer side of these strokes goes the faint dark edge
/// ([`Look::outline`], [`FRAME_OUTLINE_DIP`] wide); nothing else is drawn.
pub fn draw_frame(
    canvas: &mut Canvas<'_>,
    layout: &EditLayout,
    dpi: u32,
    radius: f32,
    look: &Look,
) {
    let (x, y, w, h) = layout.frame;
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let (thick, thin) = (layout.thick, layout.thin);
    let edge = px_of_dip(FRAME_OUTLINE_DIP, dpi).max(1) as f32;
    let arm = layout.brackets[0].arm;
    let radius = radius.min(arm / 2.0).max(0.0);
    // Where each bracket's arms end: the middle of the stroke there, where its round cap is.
    let caps: Vec<(f32, f32)> = layout
        .brackets
        .iter()
        .flat_map(|bracket| {
            let (cx, cy) = bracket.at;
            let (sx, sy) = bracket.inward();
            [(cx + sx * bracket.arm, cy), (cx, cy + sy * bracket.arm)]
        })
        .collect();
    let in_bracket = |px: f32, py: f32| {
        layout.brackets.iter().any(|bracket| {
            let (cx, cy) = bracket.at;
            let (sx, sy) = bracket.inward();
            sx * (px - cx) <= bracket.arm && sy * (py - cy) <= bracket.arm
        })
    };
    let grow = thick + 2.0 * edge;
    let (left, top, right, bottom) = canvas.span(x, y, w, h, grow);
    for py in top..bottom {
        for px in left..right {
            let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
            // How far the pixel is outside the frame's line: negative inside it.
            let signed = rounded_distance(cx, cy, x, y, w, h, radius);
            let from_line = signed.abs();
            let cap = caps
                .iter()
                .map(|(ax, ay)| ((cx - ax).powi(2) + (cy - ay).powi(2)).sqrt())
                .fold(f32::MAX, f32::min);
            let bracket = if in_bracket(cx, cy) {
                (from_line - thick / 2.0).min(cap - thick / 2.0)
            } else {
                cap - thick / 2.0
            };
            let line = from_line - thin / 2.0;
            let (distance, color) = if bracket <= line {
                (bracket, look.bracket)
            } else {
                (line, look.line)
            };
            let cover = (0.5 - distance).clamp(0.0, 1.0);
            // The dark edge: a ring just outside the stroke, on the outer side of the frame.
            if look.outline >> 24 != 0 && signed > 0.0 {
                let ring = ((0.5 - (distance - edge)).clamp(0.0, 1.0) - cover).max(0.0);
                if ring > 0.0 {
                    canvas.blend(px, py, look.outline, ring);
                }
            }
            if cover > 0.0 {
                canvas.blend(px, py, color, cover);
            }
        }
    }
}

/// The picture of a widget being edited in a window of `width` by `height` pixels on a
/// monitor of `dpi`: its `image` (as Android drew it) at its own size and in its own colors,
/// just where the widget is when it is not edited ([`EditLayout::widget`]): never lifted,
/// moved, scaled or dimmed, with no shadow and nothing drawn around it but its frame
/// ([`draw_frame`]), bent at the widget's own corners ([`corner_radius`]). The widget's own
/// clear pixels stay just visible enough to be clicked.
pub fn draw_edited(
    image: &Image,
    width: usize,
    height: usize,
    dpi: u32,
    resize_mode: u32,
    look: &Look,
) -> Vec<u8> {
    let layout = edit_layout(width as i32, height as i32, dpi, resize_mode);
    let mut pixels = vec![0u8; width * height * 4];
    let mut canvas = Canvas {
        width,
        height,
        pixels: &mut pixels,
    };
    let (wx, wy, ww, wh) = layout.widget;
    let from = (image.width as usize, image.height as usize);
    let room = (ww.max(1) as usize, wh.max(1) as usize);
    // An image of another size (drawn before a resize) keeps its own pixels from the
    // widget's top left corner, as outside an edit.
    let widget = Image {
        width: room.0 as u32,
        height: room.1 as u32,
        pixels: unscaled_at(&image.pixels, from, room, (0, 0)),
    };
    canvas.draw_image(&widget, wx, wy);
    // A widget's own clear pixels stay clickable.
    for row in wy.max(0)..(wy + wh).min(height as i32) {
        for column in wx.max(0)..(wx + ww).min(width as i32) {
            let at = (row as usize * width + column as usize) * 4 + 3;
            if canvas.pixels[at] == 0 {
                canvas.pixels[at] = 1;
            }
        }
    }
    let radius = corner_radius(&image.pixels, from, dpi);
    draw_frame(&mut canvas, &layout, dpi, radius, look);
    pixels
}

/// `image` blurred by `radius` pixels: three passes of a box blur each way, close to a
/// gaussian blur, as frosted glass shows what is behind it. Its edges repeat outwards, so the
/// blur does not darken them.
pub fn frosted(image: &Image, radius: usize) -> Image {
    let (w, h) = (image.width as usize, image.height as usize);
    if radius == 0 || w == 0 || h == 0 || image.pixels.len() < w * h * 4 {
        return image.clone();
    }
    let mut pixels = image.pixels[..w * h * 4].to_vec();
    let mut scratch = vec![0u8; pixels.len()];
    // One pass along a line of `count` pixels, `step` apart, starting at `first`.
    let pass = |from: &[u8], to: &mut [u8], first: usize, step: usize, count: usize| {
        let at = |i: isize| first + (i.clamp(0, count as isize - 1) as usize) * step;
        let reach = radius as isize;
        let span = (2 * radius + 1) as u32;
        for channel in 0..4 {
            let mut sum: u32 = (-reach..=reach)
                .map(|i| u32::from(from[at(i) * 4 + channel]))
                .sum();
            for i in 0..count as isize {
                to[at(i) * 4 + channel] = ((sum + span / 2) / span) as u8;
                sum += u32::from(from[at(i + reach + 1) * 4 + channel]);
                sum -= u32::from(from[at(i - reach) * 4 + channel]);
            }
        }
    };
    for _ in 0..3 {
        for row in 0..h {
            pass(&pixels, &mut scratch, row * w, 1, w);
        }
        for column in 0..w {
            pass(&scratch, &mut pixels, column, w, h);
        }
    }
    Image {
        width: image.width,
        height: image.height,
        pixels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget_windows::geometry::{edit_margin, BRACKET_DIP, FRAME_LINE_DIP};
    use crate::widgets::RESIZE_HORIZONTAL;

    fn alpha(pixels: &[u8], width: usize, x: usize, y: usize) -> u8 {
        pixels[(y * width + x) * 4 + 3]
    }

    /// A widget of 180 by 110 pixels, all one color, edited in its window at `dpi`: the
    /// window's size and its picture.
    fn edited(dpi: u32, look: &Look) -> (usize, usize, Vec<u8>) {
        let margin = edit_margin(dpi) as usize;
        let (width, height) = (180 + 2 * margin, 110 + 2 * margin);
        let image = Image {
            width: 180,
            height: 110,
            pixels: [10, 20, 30, 255].repeat(180 * 110),
        };
        let pixels = draw_edited(&image, width, height, dpi, RESIZE_HORIZONTAL, look);
        (width, height, pixels)
    }

    #[test]
    fn fr12_a_desktop_with_no_accent_gets_the_hosts_own() {
        let own = 0xFF11_2233;
        assert_eq!(Look::with_default_accent(true, 0, own).accent, own);
        assert_eq!(
            Look::with_default_accent(false, 0x00FF_0000, own).accent,
            own
        );
        assert_eq!(
            Look::with_default_accent(false, 0xFFAA_BBCC, own),
            Look::new(false, 0xFFAA_BBCC)
        );
    }

    #[test]
    fn fr12_a_picture_from_android_is_premultiplied() {
        // Half see-through red, straight RGBA, becomes premultiplied BGRA.
        let image = Image::from_rgba(1, 1, &[255, 0, 0, 128]);
        assert_eq!(image.pixels, vec![0, 0, 128, 128]);
    }

    /// A widget being edited is framed by four opaque white corner brackets a little outside
    /// its corners, joined by thin white lines at 45 %, each with a faint dark edge only on
    /// its outer side; the room between the frame and the widget stays clear, and no accent
    /// color is drawn.
    #[test]
    fn fr12_a_widget_being_edited_is_framed_by_white_corner_brackets_and_thin_lines() {
        let dpi = 96;
        let look = Look::new(false, 0xFF35_84E4);
        let (width, height, pixels) = edited(dpi, &look);
        let layout = edit_layout(width as i32, height as i32, dpi, RESIZE_HORIZONTAL);
        let (fx, fy, fw, fh) = layout.frame;
        let (lx, ly) = (fx as i32, fy as i32);
        let (right, bottom) = ((fx + fw) as i32, (fy + fh) as i32);
        let at = |x: i32, y: i32| {
            let i = (y as usize * width + x as usize) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
        };
        assert_eq!(alpha(&pixels, width, 0, 0), 0);
        // On the top edge, on the top left bracket's arm: opaque white.
        let arm = layout.brackets[0].arm as i32;
        assert_eq!(at(lx + arm - 4, ly), [255, 255, 255, 255]);
        // Just outside it, the faint dark edge; just inside it, nothing.
        let thick = layout.thick as i32;
        assert_eq!(at(lx + arm - 4, ly - thick / 2 - 1), [0, 0, 0, 0x26]);
        assert_eq!(at(lx + arm - 4, ly + thick / 2 + 1)[3], 0);
        // Halfway along the top edge, between the brackets: the thin line, white at 45 %.
        let line = at((fx + fw / 2.0) as i32, ly);
        assert!((110..=120).contains(&line[3]), "{line:?}");
        assert!(line[0] == line[3] && line[2] == line[3], "white: {line:?}");
        // The brackets are on every corner, whichever edges the widget resizes along.
        assert_eq!(at(right - arm + 4, bottom), [255, 255, 255, 255]);
        assert_eq!(at(lx, bottom - arm + 4), [255, 255, 255, 255]);
        // Nothing of the accent is drawn: the frame is white.
        assert!(pixels
            .chunks_exact(4)
            .all(|p| !(p[3] == 255 && (p[0], p[1], p[2]) == (0xE4, 0x84, 0x35))));
    }

    /// The widget is not lifted while it is edited: its image keeps its own place, its own
    /// size and its own colors, and the room between it and its frame shows nothing.
    #[test]
    fn fr12_an_edited_widget_keeps_its_place_size_and_color() {
        for dpi in [96, 192] {
            let look = Look::new(true, 0xFF35_84E4);
            let (width, _, pixels) = edited(dpi, &look);
            let margin = edit_margin(dpi) as usize;
            let at = |x: usize, y: usize| {
                let i = (y * width + x) * 4;
                [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
            };
            // The widget's first and last pixels are where they are outside an edit.
            assert_eq!(at(margin, margin), [10, 20, 30, 255]);
            assert_eq!(at(margin + 179, margin + 109), [10, 20, 30, 255]);
            assert_eq!(
                at(margin + 90, margin + 55),
                [10, 20, 30, 255],
                "not dimmed"
            );
            // Right outside it, above and below: clear, no shadow and no raised image.
            assert_eq!(at(margin + 90, margin - 1)[3], 0);
            assert_eq!(at(margin + 90, margin + 110)[3], 0);
            assert_eq!(at(margin - 1, margin + 55)[3], 0);
        }
    }

    /// Nothing is painted around an edited widget but its frame: no shadow, no halo. Every
    /// pixel outside the widget that has anything in it lies on the frame's strokes or their
    /// faint edge, at 100 % and at 200 %, on a light and a dark desktop.
    #[test]
    fn fr12_nothing_but_the_frame_is_painted_around_an_edited_widget() {
        for dpi in [96, 192] {
            for dark in [false, true] {
                let look = Look::new(dark, 0xFF35_84E4);
                let (width, height, pixels) = edited(dpi, &look);
                let layout = edit_layout(width as i32, height as i32, dpi, RESIZE_HORIZONTAL);
                let (wx, wy, ww, wh) = layout.widget;
                let (fx, fy, fw, fh) = layout.frame;
                let radius = (px_of_dip(8, dpi) as f32).min(layout.brackets[0].arm / 2.0);
                let reach = layout.thick / 2.0 + px_of_dip(FRAME_OUTLINE_DIP, dpi) as f32 + 1.0;
                for y in 0..height as i32 {
                    for x in 0..width as i32 {
                        let inside = x >= wx && x < wx + ww && y >= wy && y < wy + wh;
                        if inside || alpha(&pixels, width, x as usize, y as usize) == 0 {
                            continue;
                        }
                        let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                        let d = rounded_distance(cx, cy, fx, fy, fw, fh, radius).abs();
                        assert!(d <= reach, "{x},{y} at {dpi} dpi is {d} px off the frame");
                    }
                }
            }
        }
    }

    /// The frame's strokes have the sizes of a phone's: brackets 3 dp thick, lines 1 dp, in
    /// pixels at 100 % and at 200 %.
    #[test]
    fn fr12_the_frame_strokes_are_three_dp_and_one_dp_thick() {
        for (dpi, scale) in [(96, 1), (192, 2)] {
            let look = Look::new(false, 0xFF35_84E4);
            let (width, height, pixels) = edited(dpi, &look);
            let layout = edit_layout(width as i32, height as i32, dpi, RESIZE_HORIZONTAL);
            let (fx, _, fw, _) = layout.frame;
            let top = layout.widget.1 as usize;
            let column = |x: usize| (0..top).map(move |y| (y * width + x) * 4);
            // Across the straight part of the top left bracket's top arm.
            let on_arm = (fx + layout.brackets[0].arm * 0.75) as usize;
            let opaque = column(on_arm)
                .filter(|&i| pixels[i..i + 4] == [255, 255, 255, 255])
                .count();
            assert_eq!(opaque as u32, BRACKET_DIP * scale, "at {dpi} dpi");
            // Across the line in the middle of the top edge.
            let middle = (fx + fw / 2.0) as usize;
            let white: Vec<u8> = column(middle)
                .filter(|&i| pixels[i] > 0)
                .map(|i| pixels[i + 3])
                .collect();
            assert_eq!(white.len() as u32, FRAME_LINE_DIP * scale, "at {dpi} dpi");
            assert!(white.iter().all(|a| (110..=120).contains(a)), "{white:?}");
        }
    }

    /// Under a high contrast theme the frame is the theme's highlight, solid, with no edge.
    #[test]
    fn fr12_a_high_contrast_frame_is_solid_in_the_highlight() {
        let look = Look::contrast(0x0000_FF00);
        assert_eq!(look.bracket, 0xFF00_FF00);
        assert_eq!(look.line, 0xFF00_FF00);
        assert_eq!(look.outline, 0);
    }

    /// The frame fades in as the edit starts: nothing at first, all of it at the end.
    #[test]
    fn fr12_the_frame_fades_in_as_the_edit_starts() {
        use crate::widget_windows::geometry::{appear_progress, EDIT_APPEAR};
        let look = Look::new(false, 0xFF35_84E4);
        assert_eq!(look.faded(0.0).bracket >> 24, 0);
        assert_eq!(look.faded(1.0), look);
        let start = std::time::Instant::now();
        assert_eq!(appear_progress(start, start), 0.0);
        assert!(appear_progress(start, start + EDIT_APPEAR / 2) > 0.5);
        assert_eq!(appear_progress(start, start + EDIT_APPEAR), 1.0);
    }

    /// Frosting blurs what is behind it and keeps a flat color flat.
    #[test]
    fn fr12_frosting_blurs_what_is_behind_and_keeps_a_flat_color() {
        let flat = Image {
            width: 8,
            height: 8,
            pixels: [40, 80, 120, 255].repeat(64),
        };
        assert_eq!(frosted(&flat, 3), flat);
        // A white dot on black spreads out.
        let mut dot = vec![0u8; 16 * 16 * 4];
        for pixel in dot.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        let middle = (8 * 16 + 8) * 4;
        dot[middle..middle + 3].copy_from_slice(&[255, 255, 255]);
        let image = Image {
            width: 16,
            height: 16,
            pixels: dot,
        };
        let blurred = frosted(&image, 2);
        assert!(blurred.pixels[middle] < 255);
        let beside = (8 * 16 + 10) * 4;
        assert!(blurred.pixels[beside] > 0);
    }
}
