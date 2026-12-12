//! How the key map's overlay over a game looks ([`crate::key_map_windows::Scene`]): the
//! colors, sizes and places of the key hints, the editor and the notes, which every host
//! draws alike, and a painter for the hosts that draw it on the CPU.
//!
//! Windows draws the overlay with its own 2D API from [`OverlayStyle`]; Linux and macOS paint
//! it with [`paint`] into premultiplied BGRA pixels, with the text drawn by the host's own
//! text engine ([`TextImage`]), and show those pixels over the window.
//!
//! Nothing here names a host operating system API.

use crate::key_map::ControlKind;
use crate::key_map_windows::Scene;

/// A color as red, green, blue and alpha, each from 0 to 1, not premultiplied.
pub type Color = (f32, f32, f32, f32);

/// The overlay's look, at 100% (sizes grow with the window's scale).
pub struct OverlayStyle;

impl OverlayStyle {
    /// Over the game while the editor is open, so the controls stand out.
    pub const DIM: Color = (0.0, 0.0, 0.0, 0.25);
    /// A selected control's ring.
    pub const ACCENT: Color = (0.30, 0.65, 1.0, 1.0);
    /// A control's ring, and a swipe's line, wide.
    pub const LINE: f32 = 2.0;
    pub const SWIPE: Color = (1.0, 1.0, 1.0, 0.8);
    pub const SWIPE_END_RADIUS: f32 = 5.0;
    /// A mark's fill while the editor is open, and over the game.
    pub const FILL_EDITING: Color = (0.0, 0.0, 0.0, 0.55);
    pub const FILL: Color = (0.0, 0.0, 0.0, 0.35);
    /// The ring of a control with a key, and of one without.
    pub const ASSIGNED: Color = (1.0, 1.0, 1.0, 0.85);
    pub const UNASSIGNED: Color = (1.0, 0.55, 0.2, 0.9);
    pub const LABEL: Color = (1.0, 1.0, 1.0, 0.95);
    /// The smallest half side of a label's box, and the label's sizes.
    pub const LABEL_BOX: f32 = 18.0;
    pub const LABEL_MIN: f32 = 10.0;
    pub const LABEL_MAX: f32 = 22.0;
    /// A banner (the editor's instructions, a note).
    pub const BANNER: Color = (0.12, 0.12, 0.12, 0.88);
    pub const BANNER_TEXT: Color = (1.0, 1.0, 1.0, 1.0);
    pub const BANNER_MARGIN: f32 = 12.0;
    pub const BANNER_WIDTH: f32 = 720.0;
    pub const BANNER_HEIGHT: f32 = 64.0;
    pub const BANNER_RADIUS: f32 = 8.0;
    pub const BANNER_TEXT_SIZE: f32 = 13.0;
    /// The instructions' banner's top.
    pub const INSTRUCTIONS_TOP: f32 = 48.0;

    /// A mouse view's fill over the game: its area is large and lies where the game shows its
    /// world, so it is barely shaded.
    pub const VIEW_FILL: Color = (0.0, 0.0, 0.0, 0.08);

    /// A mark's fill.
    pub fn fill(editing: bool) -> Color {
        if editing {
            Self::FILL_EDITING
        } else {
            Self::FILL
        }
    }

    /// The fill of a mark of `kind`: a mouse view's area over the game is barely shaded, and
    /// every other mark as [`OverlayStyle::fill`] says.
    pub fn fill_of(kind: ControlKind, editing: bool) -> Color {
        if kind == ControlKind::MouseView && !editing {
            Self::VIEW_FILL
        } else {
            Self::fill(editing)
        }
    }

    /// A mark's ring and its width at `scale`.
    pub fn ring(selected: bool, assigned: bool, scale: f32) -> (Color, f32) {
        let line = Self::LINE * scale;
        if selected {
            (Self::ACCENT, line * 2.0)
        } else if assigned {
            (Self::ASSIGNED, line)
        } else {
            (Self::UNASSIGNED, line)
        }
    }

    /// A label's box half side and its text size, for a mark of `radius` at `scale`.
    pub fn label(radius: f32, scale: f32) -> (f32, f32) {
        (
            radius.max(Self::LABEL_BOX * scale),
            (radius * 0.5).clamp(Self::LABEL_MIN * scale, Self::LABEL_MAX * scale),
        )
    }

    /// A banner's rectangle (left, top, right, bottom) in an overlay `width` wide, with its top
    /// at `top`, and the text's rectangle inside it.
    pub fn banner(width: f32, top: f32, scale: f32) -> ([f32; 4], [f32; 4]) {
        let margin = Self::BANNER_MARGIN * scale;
        let box_width = (width - 2.0 * margin).min(Self::BANNER_WIDTH * scale);
        let left = (width - box_width) / 2.0;
        let rect = [
            left,
            top,
            left + box_width,
            top + Self::BANNER_HEIGHT * scale,
        ];
        let inner = [rect[0] + margin, rect[1], rect[2] - margin, rect[3]];
        (rect, inner)
    }

    /// The tops of the instructions' banner and of a note's, in an overlay `height` high.
    pub fn banner_tops(height: f32, scale: f32) -> (f32, f32) {
        (
            Self::INSTRUCTIONS_TOP * scale,
            height / 2.0 - Self::BANNER_HEIGHT * scale / 2.0,
        )
    }
}

/// Text as one coverage byte (0 to 255) a pixel, rows from the top, as the host's text engine
/// draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextImage {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
}

/// Draws text for [`paint`]: `text` at `px` pixels, bold or not, wrapped onto lines at most
/// `max_width` pixels wide. `None` when it cannot.
pub type DrawText<'a> = &'a mut dyn FnMut(&str, f32, bool, u32) -> Option<TextImage>;

/// Pixels being painted: premultiplied BGRA, rows from the top.
struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    /// Lays `color` over the pixel at `(x, y)` with `coverage` from 0 to 1.
    fn blend(&mut self, x: usize, y: usize, color: Color, coverage: f32) {
        let alpha = (color.3 * coverage).clamp(0.0, 1.0);
        if alpha <= 0.0 || x >= self.width || y >= self.height {
            return;
        }
        let at = (y * self.width + x) * 4;
        let source = [color.2 * alpha, color.1 * alpha, color.0 * alpha, alpha];
        for (channel, value) in source.iter().enumerate() {
            let below = f32::from(self.pixels[at + channel]) / 255.0;
            let mixed = value + below * (1.0 - alpha);
            self.pixels[at + channel] = (mixed * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// Covers every pixel whose centre's coverage `shape` gives, inside the box around
    /// (`left`, `top`) to (`right`, `bottom`).
    fn shape(&mut self, bounds: [f32; 4], color: Color, shape: impl Fn(f32, f32) -> f32) {
        let x0 = bounds[0].floor().max(0.0) as usize;
        let y0 = bounds[1].floor().max(0.0) as usize;
        let x1 = (bounds[2].ceil().max(0.0) as usize).min(self.width);
        let y1 = (bounds[3].ceil().max(0.0) as usize).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                let coverage = shape(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                self.blend(x, y, color, coverage);
            }
        }
    }

    fn fill_circle(&mut self, (cx, cy): (f32, f32), radius: f32, color: Color) {
        let bounds = [
            cx - radius - 1.0,
            cy - radius - 1.0,
            cx + radius + 1.0,
            cy + radius + 1.0,
        ];
        self.shape(bounds, color, |x, y| {
            radius + 0.5 - ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()
        });
    }

    fn ring(&mut self, (cx, cy): (f32, f32), radius: f32, width: f32, color: Color) {
        let reach = radius + width;
        let bounds = [
            cx - reach - 1.0,
            cy - reach - 1.0,
            cx + reach + 1.0,
            cy + reach + 1.0,
        ];
        self.shape(bounds, color, |x, y| {
            let distance = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            width / 2.0 + 0.5 - (distance - radius).abs()
        });
    }

    fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: Color) {
        let reach = width + 1.0;
        let bounds = [
            from.0.min(to.0) - reach,
            from.1.min(to.1) - reach,
            from.0.max(to.0) + reach,
            from.1.max(to.1) + reach,
        ];
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = dx * dx + dy * dy;
        self.shape(bounds, color, |x, y| {
            let t = if length > 0.0 {
                (((x - from.0) * dx + (y - from.1) * dy) / length).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let (px, py) = (from.0 + t * dx, from.1 + t * dy);
            width / 2.0 + 0.5 - ((x - px).powi(2) + (y - py).powi(2)).sqrt()
        });
    }

    fn rounded_rect(&mut self, rect: [f32; 4], radius: f32, color: Color) {
        self.shape(rect, color, |x, y| {
            let cx = x.clamp(rect[0] + radius, rect[2] - radius);
            let cy = y.clamp(rect[1] + radius, rect[3] - radius);
            let corner = radius + 0.5 - ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            let edge = (x - rect[0])
                .min(rect[2] - x)
                .min(y - rect[1])
                .min(rect[3] - y)
                + 0.5;
            corner.min(edge)
        });
    }

    /// `text` centred in `rect`, cut at its edges.
    fn text(&mut self, text: &TextImage, rect: [f32; 4], color: Color) {
        let left = ((rect[0] + rect[2]) / 2.0 - text.width as f32 / 2.0).round() as i64;
        let top = ((rect[1] + rect[3]) / 2.0 - text.height as f32 / 2.0).round() as i64;
        for row in 0..text.height as i64 {
            for column in 0..text.width as i64 {
                let (x, y) = (left + column, top + row);
                if x < 0 || y < 0 || (x as f32) < rect[0].floor() || (x as f32) >= rect[2].ceil() {
                    continue;
                }
                let coverage =
                    f32::from(text.alpha[(row * i64::from(text.width) + column) as usize]) / 255.0;
                self.blend(x as usize, y as usize, color, coverage);
            }
        }
    }
}

/// `scene` painted over an overlay of `size` pixels at `scale` (1.0 at 100%), as premultiplied
/// BGRA, rows from the top, with its text drawn by `text`.
pub fn paint(scene: &Scene, size: (u32, u32), scale: f32, text: DrawText<'_>) -> Vec<u8> {
    let (width, height) = (size.0.max(1) as usize, size.1.max(1) as usize);
    let mut canvas = Canvas {
        width,
        height,
        pixels: vec![0; width * height * 4],
    };
    if scene.editing {
        canvas.shape(
            [0.0, 0.0, width as f32, height as f32],
            OverlayStyle::DIM,
            |_, _| 1.0,
        );
    }
    for mark in &scene.marks {
        if let Some(end) = mark.swipe_end {
            canvas.line(
                mark.centre,
                end,
                OverlayStyle::LINE * scale,
                OverlayStyle::SWIPE,
            );
            canvas.fill_circle(
                end,
                OverlayStyle::SWIPE_END_RADIUS * scale,
                OverlayStyle::SWIPE,
            );
        }
        canvas.fill_circle(
            mark.centre,
            mark.radius,
            OverlayStyle::fill_of(mark.kind, scene.editing),
        );
        let (ring, line) = OverlayStyle::ring(mark.selected, mark.assigned, scale);
        canvas.ring(mark.centre, mark.radius, line, ring);
        let (half, px) = OverlayStyle::label(mark.radius, scale);
        let rect = [
            mark.centre.0 - half,
            mark.centre.1 - half,
            mark.centre.0 + half,
            mark.centre.1 + half,
        ];
        if let Some(label) = text(&mark.label, px, true, (2.0 * half) as u32) {
            canvas.text(&label, rect, OverlayStyle::LABEL);
        }
    }
    let (instructions_top, note_top) = OverlayStyle::banner_tops(height as f32, scale);
    let mut banner = |canvas: &mut Canvas, words: &str, top: f32| {
        let (rect, inner) = OverlayStyle::banner(width as f32, top, scale);
        canvas.rounded_rect(
            rect,
            OverlayStyle::BANNER_RADIUS * scale,
            OverlayStyle::BANNER,
        );
        let max = (inner[2] - inner[0]).max(1.0) as u32;
        if let Some(image) = text(words, OverlayStyle::BANNER_TEXT_SIZE * scale, false, max) {
            canvas.text(&image, inner, OverlayStyle::BANNER_TEXT);
        }
    };
    if let Some(words) = &scene.instructions {
        banner(&mut canvas, words, instructions_top);
    }
    if let Some(words) = &scene.note {
        banner(&mut canvas, words, note_top);
    }
    canvas.pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_map::{ControlKind, Mark};

    fn pixel(pixels: &[u8], width: u32, (x, y): (u32, u32)) -> [u8; 4] {
        let at = ((y * width + x) * 4) as usize;
        [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
    }

    fn mark(centre: (f32, f32), selected: bool) -> Mark {
        Mark {
            index: 0,
            kind: ControlKind::Tap,
            centre,
            radius: 20.0,
            label: "Space".into(),
            selected,
            swipe_end: None,
            assigned: true,
        }
    }

    #[test]
    fn fr44_the_hints_draw_a_ring_around_each_control_and_leave_the_game_clear() {
        let scene = Scene {
            marks: vec![mark((50.0, 50.0), false)],
            editing: false,
            note: None,
            instructions: None,
        };
        let mut asked = Vec::new();
        let pixels = paint(&scene, (200, 100), 1.0, &mut |words, _, bold, _| {
            asked.push((words.to_string(), bold));
            None
        });
        assert_eq!(asked, vec![("Space".to_string(), true)]);
        // Inside the mark: its dark fill.
        assert!(pixel(&pixels, 200, (50, 50))[3] > 0);
        // On the ring: nearly white.
        assert!(pixel(&pixels, 200, (70, 50))[0] > 150);
        // Away from it, the game shows through.
        assert_eq!(pixel(&pixels, 200, (150, 90)), [0, 0, 0, 0]);
    }

    #[test]
    fn fr44_a_mouse_views_area_is_shown_and_barely_shades_the_game() {
        let view = Mark {
            kind: ControlKind::MouseView,
            radius: 40.0,
            label: "Ctrl+Shift+M".into(),
            ..mark((100.0, 50.0), false)
        };
        let tap = mark((100.0, 50.0), false);
        let paint_one = |mark: Mark, editing: bool| {
            let scene = Scene {
                marks: vec![mark],
                editing,
                note: None,
                instructions: None,
            };
            paint(&scene, (200, 100), 1.0, &mut |_, _, _, _| None)
        };
        let over_game = paint_one(view.clone(), false);
        // Its ring shows where the area ends; inside, the game is shaded far less than under
        // a key's mark.
        assert!(pixel(&over_game, 200, (140, 50))[0] > 150);
        let inside = pixel(&over_game, 200, (100, 20))[3];
        assert!(inside > 0);
        assert!(inside < pixel(&paint_one(tap, false), 200, (100, 50))[3]);
        // In the editor it is filled as every control is.
        assert_eq!(
            OverlayStyle::fill_of(ControlKind::MouseView, true),
            OverlayStyle::FILL_EDITING
        );
    }

    #[test]
    fn fr44_the_editor_dims_the_game_and_shows_its_instructions_at_the_top() {
        let scene = Scene {
            marks: Vec::new(),
            editing: true,
            note: None,
            instructions: Some("Right-click".into()),
        };
        let mut sizes = Vec::new();
        let pixels = paint(&scene, (800, 400), 2.0, &mut |_, px, _, width| {
            sizes.push((px, width));
            Some(TextImage {
                width: 4,
                height: 4,
                alpha: vec![255; 16],
            })
        });
        // 13 px at 200%, inside a banner 800 - 2 * 24 wide with 24 px margins.
        assert_eq!(sizes, vec![(26.0, 704)]);
        assert!(pixel(&pixels, 800, (1, 399))[3] > 0, "dimmed");
        // The banner's top at 48 px at 100%, so 96 at 200%.
        let (rect, _) = OverlayStyle::banner(800.0, 96.0, 2.0);
        assert!(pixel(&pixels, 800, (400, rect[1] as u32 + 4))[3] > 200);
    }
}
