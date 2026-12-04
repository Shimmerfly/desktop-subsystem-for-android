//! The parts of a flyout's look (a menu or another small surface that opens over the desktop)
//! that do not depend on the host: the color an acrylic material's tint comes to over its
//! blurred backdrop ([`Acrylic`]), the soft shadow under it ([`Shadow`]), and the way it
//! slides and fades in as it opens ([`Entrance`]). Each host supplies its design system's
//! values and draws the result with its own window system.

use crate::widget_windows::paint::{frosted, rounded_distance, Image};

/// A color as `0xAARRGGBB`, its alpha not premultiplied.
pub type Argb = u32;

/// An acrylic material as a design system gives it: a tint color with its opacity, and the
/// opacity of the luminosity layer under the tint, which sets how light the material is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Acrylic {
    /// The tint; its own alpha multiplies `tint_opacity`.
    pub tint: Argb,
    pub tint_opacity: f64,
    pub luminosity_opacity: f64,
}

impl Acrylic {
    /// The one color that, laid over the blurred backdrop with ordinary alpha blending, gives
    /// the material its luminance: the luminosity layer (the tint's color at
    /// `luminosity_opacity`) under the tint layer (the tint at `tint_opacity`).
    ///
    /// A luminosity blend keeps the backdrop's hue and saturation and takes only its
    /// lightness from the layer, which ordinary blending cannot do: the backdrop's colors
    /// show through this color less strongly than through the real material. The lightness,
    /// which is what makes the material read as light or dark, comes out the same.
    pub fn overlay(&self) -> Argb {
        let luminosity = self.luminosity_opacity.clamp(0.0, 1.0);
        let tint_alpha = f64::from(self.tint >> 24) / 255.0;
        let tint = (self.tint_opacity * tint_alpha).clamp(0.0, 1.0);
        let alpha = 1.0 - (1.0 - luminosity) * (1.0 - tint);
        let byte = (alpha * 255.0).round().clamp(0.0, 255.0) as u32;
        (byte << 24) | (self.tint & 0x00FF_FFFF)
    }
}

/// The space a shadow needs around the surface that casts it, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Margins {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// A drop shadow as design tools give it: moved down by `offset_y`, blurred by `blur` (twice
/// the gaussian's standard deviation, as a CSS or Figma blur radius is), in `color`, whose
/// alpha is the shadow's opacity where it is darkest. Lengths are in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub offset_y: f32,
    pub blur: f32,
    pub color: Argb,
}

impl Shadow {
    /// The shadow with its lengths multiplied by `scale` (a monitor's scale: 1.5 at 150%).
    pub fn scaled(&self, scale: f32) -> Shadow {
        Shadow {
            offset_y: self.offset_y * scale,
            blur: self.blur * scale,
            ..*self
        }
    }

    /// How far the shadow reaches past the surface on each side: three standard deviations of
    /// its blur, shifted by its offset.
    pub fn margins(&self) -> Margins {
        let reach = (self.blur.max(0.0) * 1.5).ceil() as i32;
        let offset = self.offset_y.round() as i32;
        Margins {
            left: reach,
            top: (reach - offset).max(0),
            right: reach,
            bottom: (reach + offset).max(0),
        }
    }

    /// The radius of each of the three box blurs that together come closest to the shadow's
    /// gaussian: three boxes of radius `r` spread a point as far as a gaussian whose variance
    /// is `r * (r + 1)`.
    pub fn box_radius(&self) -> usize {
        let sigma = f64::from(self.blur.max(0.0)) / 2.0;
        (((1.0 + 4.0 * sigma * sigma).sqrt() - 1.0) / 2.0).round() as usize
    }

    /// The shadow of a surface of `width` by `height` pixels with corners rounded to
    /// `radius`, as premultiplied BGRA pixels of the surface's size grown by
    /// [`Shadow::margins`]. The surface sits at (`margins.left`, `margins.top`) in the
    /// picture, and its own area is left clear: a see-through surface must not show its own
    /// shadow through it.
    pub fn picture(&self, width: u32, height: u32, radius: f32) -> Image {
        let m = self.margins();
        let w = (width as i32 + m.left + m.right).max(0) as usize;
        let h = (height as i32 + m.top + m.bottom).max(0) as usize;
        let (sw, sh) = (width as f32, height as f32);
        let mut pixels = vec![0u8; w * h * 4];
        let coverage = |x: usize, y: usize, top: f32| {
            let d = rounded_distance(
                x as f32 + 0.5,
                y as f32 + 0.5,
                m.left as f32,
                top,
                sw,
                sh,
                radius,
            );
            (0.5 - d).clamp(0.0, 1.0)
        };
        let shadow_top = m.top as f32 + self.offset_y;
        let premultiplied = |alpha: f32| {
            crate::color::premultiplied(self.color, f64::from(alpha))
                .map(|value| value.round().clamp(0.0, 255.0) as u8)
        };
        for y in 0..h {
            for x in 0..w {
                let cover = coverage(x, y, shadow_top);
                if cover > 0.0 {
                    let at = (y * w + x) * 4;
                    pixels[at..at + 4].copy_from_slice(&premultiplied(cover));
                }
            }
        }
        let image = Image {
            width: w as u32,
            height: h as u32,
            pixels,
        };
        let mut image = frosted(&image, self.box_radius());
        for y in 0..h {
            for x in 0..w {
                let inside = coverage(x, y, m.top as f32);
                if inside > 0.0 {
                    let at = (y * w + x) * 4;
                    for value in &mut image.pixels[at..at + 4] {
                        *value = (f32::from(*value) * (1.0 - inside)).round() as u8;
                    }
                }
            }
        }
        image
    }
}

/// The shadows of `layers` together (a design system's elevation is often a tight shadow and
/// a wide one), around a surface of `width` by `height` pixels with corners rounded to
/// `radius`: premultiplied BGRA pixels and the margins they reach past the surface on each
/// side. Each layer is laid over the ones before it.
pub fn shadows(layers: &[Shadow], width: u32, height: u32, radius: f32) -> (Image, Margins) {
    let mut m = Margins::default();
    for layer in layers {
        let each = layer.margins();
        m.left = m.left.max(each.left);
        m.top = m.top.max(each.top);
        m.right = m.right.max(each.right);
        m.bottom = m.bottom.max(each.bottom);
    }
    let w = (width as i32 + m.left + m.right).max(0) as usize;
    let h = (height as i32 + m.top + m.bottom).max(0) as usize;
    let mut pixels = vec![0u8; w * h * 4];
    for layer in layers {
        let each = layer.margins();
        let picture = layer.picture(width, height, radius);
        let (dx, dy) = ((m.left - each.left) as usize, (m.top - each.top) as usize);
        let pw = picture.width as usize;
        for (row, line) in picture.pixels.chunks_exact(pw * 4).enumerate() {
            for (column, source) in line.chunks_exact(4).enumerate() {
                let at = ((row + dy) * w + column + dx) * 4;
                let keep = 1.0 - f32::from(source[3]) / 255.0;
                for channel in 0..4 {
                    let under = f32::from(pixels[at + channel]);
                    pixels[at + channel] = (f32::from(source[channel]) + under * keep)
                        .round()
                        .min(255.0) as u8;
                }
            }
        }
    }
    let image = Image {
        width: w as u32,
        height: h as u32,
        pixels,
    };
    (image, m)
}

/// Where a cubic Bézier timing curve from (0, 0) to (1, 1), with its control points at
/// (`x1`, `y1`) and (`x2`, `y2`) as a key spline gives them, is at time `t` (0 to 1).
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    let at = |a: f64, b: f64, s: f64| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    // The curve's parameter whose x is `t`, by halving: x grows with the parameter.
    let (mut low, mut high) = (0.0f64, 1.0f64);
    for _ in 0..48 {
        let middle = (low + high) / 2.0;
        if at(x1, x2, middle) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    at(y1, y2, (low + high) / 2.0)
}

/// How a flyout comes in as it opens: it slides `distance` pixels towards where it ends over
/// `slide_ms` along the timing curve `spline` (x1, y1, x2, y2), and fades in from clear over
/// `fade_ms`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Entrance {
    pub slide_ms: u32,
    pub fade_ms: u32,
    pub distance: f64,
    pub spline: (f64, f64, f64, f64),
}

/// One moment of an [`Entrance`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EntranceFrame {
    /// How far the flyout still is from where it ends, in pixels (0 once it is there).
    pub offset: f64,
    /// How opaque its content is, 0 to 1.
    pub opacity: f64,
    /// Whether the entrance is over.
    pub done: bool,
}

impl Entrance {
    /// The entrance `elapsed_ms` after the flyout opened.
    pub fn at(&self, elapsed_ms: f64) -> EntranceFrame {
        let elapsed = elapsed_ms.max(0.0);
        let progress = |total: u32| {
            if total == 0 {
                1.0
            } else {
                (elapsed / f64::from(total)).min(1.0)
            }
        };
        let (x1, y1, x2, y2) = self.spline;
        let slid = cubic_bezier(x1, y1, x2, y2, progress(self.slide_ms));
        let done = elapsed >= f64::from(self.slide_ms.max(self.fade_ms));
        EntranceFrame {
            offset: if done {
                0.0
            } else {
                self.distance * (1.0 - slid)
            },
            opacity: progress(self.fade_ms),
            done,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(image: &Image, x: usize, y: usize) -> u8 {
        image.pixels[(y * image.width as usize + x) * 4 + 3]
    }

    #[test]
    fn fr24_an_acrylic_tint_comes_to_one_color_as_light_as_the_material() {
        // A dark material: a gray tint at 15% over a luminosity layer at 96%.
        let dark = Acrylic {
            tint: 0xFF2C_2C2C,
            tint_opacity: 0.15,
            luminosity_opacity: 0.96,
        };
        let overlay = dark.overlay();
        assert_eq!(overlay & 0x00FF_FFFF, 0x2C_2C2C);
        // 1 - 0.04 * 0.85 = 0.966.
        assert_eq!(overlay >> 24, 246);
        // A light one with no tint at all is the luminosity layer alone.
        let light = Acrylic {
            tint: 0xFFFC_FCFC,
            tint_opacity: 0.0,
            luminosity_opacity: 0.85,
        };
        assert_eq!(light.overlay(), 0xD9FC_FCFC);
        // A see-through tint color adds nothing more.
        let clear = Acrylic {
            tint: 0x00FF_FFFF,
            tint_opacity: 1.0,
            luminosity_opacity: 0.5,
        };
        assert_eq!(clear.overlay() >> 24, 128);
    }

    #[test]
    fn fr24_a_shadow_falls_below_the_surface_and_leaves_its_area_clear() {
        let shadow = Shadow {
            offset_y: 8.0,
            blur: 16.0,
            color: 0x24_000000,
        };
        let m = shadow.margins();
        assert_eq!(
            m,
            Margins {
                left: 24,
                top: 16,
                right: 24,
                bottom: 32
            }
        );
        assert_eq!(shadow.box_radius(), 8);
        let picture = shadow.picture(100, 60, 8.0);
        assert_eq!(picture.width, 148);
        assert_eq!(picture.height, 108);
        let (left, top) = (m.left as usize, m.top as usize);
        // Nothing inside the surface.
        assert_eq!(alpha(&picture, left + 50, top + 30), 0);
        // Darker below the surface than above it, and the far edges fade to nothing.
        let below = alpha(&picture, left + 50, top + 60 + 4);
        let above = alpha(&picture, left + 50, top - 4);
        assert!(below > above, "below {below}, above {above}");
        assert!(below <= 0x24);
        assert_eq!(alpha(&picture, 0, 0), 0);
        assert_eq!(alpha(&picture, left + 50, picture.height as usize - 1), 0);
        // Premultiplied black: no channel above its alpha.
        assert!(picture
            .pixels
            .chunks_exact(4)
            .all(|p| p[0] <= p[3] && p[2] <= p[3]));
        // At 150% everything is half again as large.
        let big = shadow.scaled(1.5);
        assert_eq!(big.margins().bottom, 48);
    }

    #[test]
    fn fr24_a_tight_and_a_wide_shadow_add_up_around_the_surface() {
        let tight = Shadow {
            offset_y: 0.0,
            blur: 2.0,
            color: 0x1F_000000,
        };
        let wide = Shadow {
            offset_y: 8.0,
            blur: 16.0,
            color: 0x24_000000,
        };
        let (both, m) = shadows(&[tight, wide], 100, 60, 8.0);
        // The wide one reaches furthest on every side.
        assert_eq!(m, wide.margins());
        assert_eq!((both.width, both.height), (148, 108));
        // Right beside the surface's side, both add to more than the wide one alone.
        let alone = wide.picture(100, 60, 8.0);
        let (x, y) = (m.left as usize - 1, m.top as usize + 30);
        assert!(alpha(&both, x, y) > alpha(&alone, x, y));
        // The surface's own area stays clear.
        assert_eq!(alpha(&both, m.left as usize + 50, m.top as usize + 30), 0);
        // No layers, no shadow.
        let (none, nothing) = shadows(&[], 10, 10, 0.0);
        assert_eq!((none.width, nothing), (10, Margins::default()));
    }

    #[test]
    fn fr24_the_timing_curve_starts_fast_and_settles() {
        // The fast-out, slow-in key spline (0, 0, 0, 1).
        let ease = |t| cubic_bezier(0.0, 0.0, 0.0, 1.0, t);
        assert!(ease(0.0).abs() < 1e-6);
        assert!((ease(1.0) - 1.0).abs() < 1e-6);
        assert!(ease(0.25) > 0.6, "most of the way early: {}", ease(0.25));
        assert!(ease(0.5) < ease(0.75));
        // A straight curve is linear.
        let linear = cubic_bezier(1.0 / 3.0, 1.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0, 0.4);
        assert!((linear - 0.4).abs() < 1e-3);
    }

    #[test]
    fn fr24_a_flyout_slides_and_fades_in_and_then_stays() {
        let entrance = Entrance {
            slide_ms: 250,
            fade_ms: 83,
            distance: 20.0,
            spline: (0.0, 0.0, 0.0, 1.0),
        };
        let start = entrance.at(0.0);
        assert_eq!(
            (start.offset, start.opacity, start.done),
            (20.0, 0.0, false)
        );
        let early = entrance.at(83.0);
        assert_eq!(early.opacity, 1.0);
        assert!(early.offset > 0.0 && early.offset < 10.0);
        let end = entrance.at(250.0);
        assert_eq!((end.offset, end.opacity, end.done), (0.0, 1.0, true));
        // No animation at all: there at once.
        let none = Entrance {
            slide_ms: 0,
            fade_ms: 0,
            ..entrance
        };
        assert!(none.at(0.0).done);
    }
}
