//! Whether the title bar's icon stands out against the title bar under it, and the plate it
//! is drawn on when it does not.
//!
//! The title bar draws an adaptive icon's logo alone, enlarged to the size of a whole icon
//! ([`super::caption::caption_icon`]), and an app without an adaptive icon's whole launcher
//! icon, both with nothing behind them. An icon then vanishes only when its picture has the
//! colour of the band under it: a white logo on a white title bar, or a white square icon
//! whose picture is a pale grey. A white square icon with a dark picture, as Calculator's, does
//! not: its square merges into a white band, but the picture on it stands out, and the icon is
//! read by its picture.
//!
//! So the window reads each icon once, when it is loaded at a size ([`TitleIcon::new`]): the
//! icon's own uniform background, when it has one (the square, circle or squircle of an older
//! launcher icon, found from the icon's outline), and the luminance of every pixel of the
//! picture on it. For the band's luminance ([`background_luminance`]) it then tells, with two
//! searches in that list, whether the icon stands out ([`TitleIcon::needs_plate`]): its
//! background stands out against the band, or enough of its picture does. When it does not,
//! the icon is drawn on a borderless pale plate in a grey the picture stands out against
//! ([`TitleIcon::pixels`]): the plate takes the place of the icon's own background, or, for an
//! icon without one, fills the icon's box behind it with rounded corners. The icon keeps its
//! size, and nothing is drawn around it. The choice follows the band when its colour changes,
//! with a gap between the limits for gaining and losing the plate, so a band near the limit
//! does not make the plate flicker. It does not follow the window's activation: an inactive
//! window dims the icon as it is, plate or not, so focus never adds or takes away a plate.

use super::caption::{relative_luminance, BandSample, CaptionTone};
use crate::png;

/// The largest image a title bar icon is decoded from, in pixels on a side, so a broken
/// message cannot take much memory.
pub const MAX_ICON_SOURCE: u32 = 2048;

/// The app's icon and its title bar's icon, as PNG images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionIconSource {
    pub icon_png: Vec<u8>,
    /// An adaptive icon's foreground layer alone; empty when the icon is not adaptive.
    pub caption_icon_png: Vec<u8>,
}

impl CaptionIconSource {
    /// The image the title bar draws: the foreground layer when there is one.
    pub fn caption_png(&self) -> &[u8] {
        if self.caption_icon_png.is_empty() {
            &self.icon_png
        } else {
            &self.caption_icon_png
        }
    }

    /// Whether the title bar draws an adaptive icon's foreground alone, with no plate behind
    /// it ([`CaptionIconSource::caption_png`]).
    pub fn is_logo(&self) -> bool {
        !self.caption_icon_png.is_empty()
    }
}

/// The icon a title bar takes from `icon_png` and `caption_icon_png`, or `None` when `icon_png`
/// is not a PNG of a sensible size, so the icon a window has is kept. A foreground layer that
/// is not one is left out, and the title bar draws the whole icon.
pub fn caption_icon_source(
    icon_png: Vec<u8>,
    caption_icon_png: Vec<u8>,
) -> Option<CaptionIconSource> {
    let readable = |png: &[u8]| {
        png::size(png).is_some_and(|(w, h)| w <= MAX_ICON_SOURCE && h <= MAX_ICON_SOURCE)
    };
    if !readable(&icon_png) {
        return None;
    }
    let caption_icon_png = if readable(&caption_icon_png) {
        caption_icon_png
    } else {
        Vec::new()
    };
    Some(CaptionIconSource {
        icon_png,
        caption_icon_png,
    })
}

/// How the title bar draws the app's icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconLook {
    /// The icon as it is, with nothing behind it: it stands out against the band.
    Bare,
    /// The icon on a borderless pale plate, its size unchanged: its picture would vanish into
    /// the band.
    Plate,
}

/// The luminance (0 black, 1 white) of the title bar behind the icon: the colour the band is
/// filled with when the window fills it (never over an app that draws its own title bar), else
/// the band as the app's frame shows it, else what the glyphs' tone says it is (dark glyphs
/// stand on a light band).
pub fn background_luminance(sample: BandSample, app_drawn: bool, tone: CaptionTone) -> f64 {
    if let Some(fill) = sample.fill.filter(|_| !app_drawn) {
        return relative_luminance(fill);
    }
    if let Some(luminance) = sample.luminance {
        return f64::from(luminance) / 1000.0;
    }
    match tone {
        CaptionTone::DarkGlyphs => 1.0,
        CaptionTone::LightGlyphs => 0.0,
    }
}

/// The contrast ratio of two luminances, from 1 (the same) to 21 (black and white).
pub fn contrast_ratio(a: f64, b: f64) -> f64 {
    let (light, dark) = if a >= b { (a, b) } else { (b, a) };
    (light + 0.05) / (dark + 0.05)
}

/// A pixel of an icon's picture stands out against the band from this contrast ratio on. It is
/// below the 3 to 1 of a control's edge on purpose: an icon is read by its whole shape, and a
/// mid-tone colour of a many-coloured logo still shows. Calculator's dark grey picture is 7 to
/// 1 against a white band; a pale grey picture (`#E0E0E0`, 1.3 to 1) or a white one is not
/// read.
pub const STANDS_OUT_FROM: f64 = 2.0;

/// How much more contrast an icon's own background needs to drop a plate already drawn than to
/// go without one, so a band near the limit keeps what it has.
const BACKGROUND_RETURN: f64 = 1.25;

/// The contrast ratio the plate gives the picture's middle luminance: the 3 to 1 of a graphical
/// object against what is next to it. The plate is the grey nearest the picture that reaches
/// it, so it is as pale a plate as does the work.
pub const PLATE_CONTRAST: f64 = 3.0;

/// How opaque (of 255) a pixel must be to count as part of the icon here.
const OPAQUE_FROM: u8 = 128;

/// How far apart two colours may be, in each channel of 255, and still count as the one colour
/// of an icon's own background, which keeps its antialiasing and slight shading in it.
const SAME_COLOUR: u32 = 24;

/// The straight colour of a premultiplied BGRA `pixel`, 0xFFRRGGBB.
fn straight(pixel: &[u8]) -> u32 {
    let alpha = u32::from(pixel[3]);
    if alpha == 0 {
        return 0xFF00_0000;
    }
    let channel = |value: u8| ((u32::from(value) * 255 + alpha / 2) / alpha).min(255);
    0xFF00_0000 | (channel(pixel[2]) << 16) | (channel(pixel[1]) << 8) | channel(pixel[0])
}

/// Whether two colours count as one ([`SAME_COLOUR`]).
fn same_colour(a: u32, b: u32) -> bool {
    [0, 8, 16]
        .iter()
        .all(|shift| ((a >> shift) & 0xff).abs_diff((b >> shift) & 0xff) <= SAME_COLOUR)
}

/// The pixels next to pixel `at` of a `side` square, above, below, left and right.
fn neighbours(at: usize, side: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (at % side, at / side);
    [
        (y > 0).then(|| at - side),
        (y + 1 < side).then(|| at + side),
        (x > 0).then(|| at - 1),
        (x + 1 < side).then(|| at + 1),
    ]
    .into_iter()
    .flatten()
}

/// An icon's own background: its colour and which pixels it covers.
struct Background {
    colour: u32,
    covers: Vec<bool>,
}

/// The uniform background of `icon` (premultiplied BGRA, `side` square), as an older launcher
/// icon has under its picture, or `None`. It is the colour of at least three quarters of the
/// icon's outline (its opaque pixels on the edge of the box or next to a clear one), spread from
/// the outline over the opaque pixels of that colour, in an icon at least half opaque (a circle
/// fills 79% of its square, a squircle more, a bare logo less). An icon all of one colour has no
/// picture on a background, so none is found, unless it fills its whole box: a plate behind it
/// could never show, so the whole icon counts as its background, which the plate replaces.
fn own_background(icon: &[u8], side: usize) -> Option<Background> {
    let count = side * side;
    let opaque = |at: usize| icon[at * 4 + 3] >= OPAQUE_FROM;
    let colour_at = |at: usize| straight(&icon[at * 4..at * 4 + 4]);
    if (0..count).filter(|&at| opaque(at)).count() * 2 < count {
        return None;
    }
    let outline: Vec<usize> = (0..count)
        .filter(|&at| {
            let (x, y) = (at % side, at / side);
            opaque(at)
                && (x == 0
                    || y == 0
                    || x + 1 == side
                    || y + 1 == side
                    || neighbours(at, side).any(|next| !opaque(next)))
        })
        .collect();
    let (colour, matching) = outline
        .iter()
        .map(|&at| {
            let colour = colour_at(at);
            let matching = outline
                .iter()
                .filter(|&&other| same_colour(colour, colour_at(other)))
                .count();
            (colour, matching)
        })
        .max_by_key(|(_, matching)| *matching)?;
    if matching * 4 < outline.len() * 3 {
        return None;
    }
    let mut covers = vec![false; count];
    let mut todo: Vec<usize> = outline
        .into_iter()
        .filter(|&at| same_colour(colour, colour_at(at)))
        .collect();
    for &at in &todo {
        covers[at] = true;
    }
    while let Some(at) = todo.pop() {
        for next in neighbours(at, side) {
            if !covers[next] && opaque(next) && same_colour(colour, colour_at(next)) {
                covers[next] = true;
                todo.push(next);
            }
        }
    }
    let picture = (0..count).any(|at| opaque(at) && !covers[at]);
    let full = (0..count).all(opaque);
    (picture || full).then_some(Background { colour, covers })
}

/// The luminances of the opaque pixels of `icon` (premultiplied BGRA) that `skip` leaves,
/// sorted.
fn picture_luminances(icon: &[u8], skip: impl Fn(usize) -> bool) -> Vec<f32> {
    let mut luminances: Vec<f32> = icon
        .chunks_exact(4)
        .enumerate()
        .filter(|(at, pixel)| pixel[3] >= OPAQUE_FROM && !skip(*at))
        .map(|(_, pixel)| relative_luminance(straight(pixel)) as f32)
        .collect();
    luminances.sort_by(f32::total_cmp);
    luminances
}

/// Whether a picture of the sorted `luminances` needs a plate over a band of luminance
/// `background`: too few of its pixels stand out against it ([`STANDS_OUT_FROM`]). A bare icon
/// takes a plate once fewer than a third of them stand out, and a plated one (`plated`) loses
/// it only once half of them do, so a band near the limit keeps what it has. A picture with no
/// pixel needs none.
fn picture_needs_plate(luminances: &[f32], background: f64, plated: bool) -> bool {
    if luminances.is_empty() {
        return false;
    }
    // The contrast ratio reaches the limit at a luminance this far above the band, or this far
    // below it.
    let above = STANDS_OUT_FROM * (background + 0.05) - 0.05;
    let below = (background + 0.05) / STANDS_OUT_FROM - 0.05;
    let darker = luminances.partition_point(|&luminance| f64::from(luminance) <= below);
    let lighter =
        luminances.len() - luminances.partition_point(|&luminance| f64::from(luminance) < above);
    let standing = darker + lighter;
    if plated {
        standing * 2 < luminances.len()
    } else {
        standing * 3 < luminances.len()
    }
}

/// Whether `logo` (premultiplied BGRA, an icon with no background of its own) needs a plate
/// over a band of luminance `background`: too few of its opaque pixels stand out against it
/// ([`STANDS_OUT_FROM`]), with the gap of [`TitleIcon::needs_plate`] for one already `plated`.
pub fn needs_plate(logo: &[u8], background: f64, plated: bool) -> bool {
    picture_needs_plate(&picture_luminances(logo, |_| false), background, plated)
}

/// The luminance whose contrast with black equals its contrast with white.
fn middle_luminance() -> f64 {
    (1.05f64 * 0.05).sqrt() - 0.05
}

/// The grey of the plate behind a picture of the sorted `luminances`: darker than a picture
/// lighter than [`middle_luminance`], lighter than a darker one, at [`PLATE_CONTRAST`] from the
/// picture's middle luminance (or as far as black or white go), 0xFFRRGGBB.
fn plate_colour(luminances: &[f32]) -> u32 {
    let middle = luminances
        .get(luminances.len() / 2)
        .map_or(1.0, |luminance| f64::from(*luminance));
    let darker = middle >= middle_luminance();
    let level = if darker {
        (middle + 0.05) / PLATE_CONTRAST - 0.05
    } else {
        PLATE_CONTRAST * (middle + 0.05) - 0.05
    }
    .clamp(0.0, 1.0);
    // sRGB's encoding of a luminance; rounded away from the picture, so the contrast is met.
    let encoded = if level <= 0.003_130_8 {
        12.92 * level
    } else {
        1.055 * level.powf(1.0 / 2.4) - 0.055
    } * 255.0;
    let grey = if darker {
        encoded.floor()
    } else {
        encoded.ceil()
    }
    .clamp(0.0, 255.0) as u32;
    0xFF00_0000 | (grey << 16) | (grey << 8) | grey
}

/// The title bar's icon at one size, read once: its pixels, its own background and its
/// picture's luminances, so the look for a band is two searches and no pixel is read again.
#[derive(Debug, Clone)]
pub struct TitleIcon {
    side: u32,
    /// The icon as it is, premultiplied BGRA, `side` square.
    bare: Vec<u8>,
    /// The luminance of the icon's own background, when it has one.
    background: Option<f64>,
    /// The luminances of the picture's pixels (all the opaque ones of an icon with no
    /// background of its own), sorted.
    picture: Vec<f32>,
    /// The icon on its plate, made the first time the band calls for it.
    plated: std::cell::OnceCell<Vec<u8>>,
}

impl TitleIcon {
    /// The title bar's icon from `pixels` (premultiplied BGRA rows, `side` square): an adaptive
    /// icon's logo alone or a whole icon. `None` when there is no such icon.
    pub fn new(mut pixels: Vec<u8>, side: u32) -> Option<TitleIcon> {
        let length = side as usize * side as usize * 4;
        if side == 0 || pixels.len() < length {
            return None;
        }
        pixels.truncate(length);
        let own = own_background(&pixels, side as usize);
        let mut picture =
            picture_luminances(&pixels, |at| own.as_ref().is_some_and(|own| own.covers[at]));
        // An icon all background is judged, and given its plate's grey, by that colour.
        if picture.is_empty() {
            picture = picture_luminances(&pixels, |_| false);
        }
        Some(TitleIcon {
            side,
            background: own.map(|own| relative_luminance(own.colour)),
            picture,
            bare: pixels,
            plated: std::cell::OnceCell::new(),
        })
    }

    /// The side the icon was read at, in pixels.
    pub fn side(&self) -> u32 {
        self.side
    }

    /// Whether the icon needs a plate over a band of luminance `background`: its own
    /// background, if it has one, does not stand out against the band, and too few of the
    /// pixels of its picture do ([`STANDS_OUT_FROM`]). `plated` says it has one now, which it
    /// keeps until the icon stands out with some room, so a band near the limit does not make
    /// the plate flicker.
    pub fn needs_plate(&self, background: f64, plated: bool) -> bool {
        if let Some(own) = self.background {
            let limit = if plated {
                STANDS_OUT_FROM * BACKGROUND_RETURN
            } else {
                STANDS_OUT_FROM
            };
            if contrast_ratio(own, background) >= limit {
                return false;
            }
        }
        picture_needs_plate(&self.picture, background, plated)
    }

    /// How the icon is drawn over a band of luminance `background`, `shown` being how it is
    /// drawn now.
    pub fn look(&self, background: f64, shown: Option<IconLook>) -> IconLook {
        if self.needs_plate(background, shown == Some(IconLook::Plate)) {
            IconLook::Plate
        } else {
            IconLook::Bare
        }
    }

    /// The icon drawn as `look`, premultiplied BGRA rows, `side` square.
    pub fn pixels(&self, look: IconLook) -> &[u8] {
        match look {
            IconLook::Bare => &self.bare,
            IconLook::Plate => self.plated.get_or_init(|| self.on_plate()),
        }
    }

    /// The icon on a borderless plate of [`plate_colour`], its size unchanged: the plate takes
    /// the place of the icon's own background (its edge's antialiasing too), or, for an icon
    /// without one, fills the icon's box behind it, its corners rounded a quarter of the side.
    fn on_plate(&self) -> Vec<u8> {
        let side = self.side as usize;
        let colour = plate_colour(&self.picture);
        let own = own_background(&self.bare, side);
        let mut out = self.bare.clone();
        if let Some(own) = own {
            for (at, pixel) in out.chunks_exact_mut(4).enumerate() {
                let alpha = pixel[3];
                if own.covers[at] || (alpha > 0 && alpha < OPAQUE_FROM) {
                    let plate = premultiplied(colour, f64::from(alpha) / 255.0);
                    for (slot, value) in pixel.iter_mut().zip(plate) {
                        *slot = (value * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            return out;
        }
        let size = side as f64;
        let radius = size / 4.0;
        for (at, pixel) in out.chunks_exact_mut(4).enumerate() {
            let (x, y) = ((at % side) as f64 + 0.5, (at / side) as f64 + 0.5);
            let plate = premultiplied(colour, rounded_coverage(x, y, size, radius));
            let top = [
                f64::from(pixel[0]) / 255.0,
                f64::from(pixel[1]) / 255.0,
                f64::from(pixel[2]) / 255.0,
                f64::from(pixel[3]) / 255.0,
            ];
            for channel in 0..4 {
                // The icon over the plate, both premultiplied.
                let value = top[channel] + plate[channel] * (1.0 - top[3]);
                pixel[channel] = (value * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        out
    }
}

/// How much of the pixel centred on (`x`, `y`) a rounded square `size` across with corners of
/// `radius` covers, antialiased over one pixel.
fn rounded_coverage(x: f64, y: f64, size: f64, radius: f64) -> f64 {
    let nearest = |value: f64| value.clamp(radius, size - radius);
    let (dx, dy) = (x - nearest(x), y - nearest(y));
    let outside = (dx * dx + dy * dy).sqrt() - radius;
    let edge = x.min(y).min(size - x).min(size - y);
    let corner = (0.5 - outside).clamp(0.0, 1.0);
    corner.min((edge + 0.5).clamp(0.0, 1.0))
}

/// `argb` premultiplied by `coverage`, as blue, green, red and alpha from 0 to 1.
fn premultiplied(argb: u32, coverage: f64) -> [f64; 4] {
    let alpha = f64::from(argb >> 24) / 255.0 * coverage;
    let channel = |shift: u32| f64::from((argb >> shift) & 0xff) / 255.0 * alpha;
    [channel(0), channel(8), channel(16), alpha]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG signature and header chunk of `width` x `height`; enough for `png::size`.
    fn header(width: u32, height: u32) -> Vec<u8> {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        png
    }

    #[test]
    fn fr22_caption_uses_the_foreground_layer_when_given() {
        let adaptive = caption_icon_source(header(108, 108), header(64, 64)).unwrap();
        assert_eq!(adaptive.caption_png(), header(64, 64).as_slice());
        assert!(adaptive.is_logo());
        let plain = caption_icon_source(header(108, 108), Vec::new()).unwrap();
        assert_eq!(plain.caption_png(), header(108, 108).as_slice());
        assert!(!plain.is_logo());
    }

    #[test]
    fn fr22_oversized_icon_is_refused() {
        assert_eq!(
            caption_icon_source(header(MAX_ICON_SOURCE + 1, 16), Vec::new()),
            None
        );
        assert_eq!(
            caption_icon_source(header(16, MAX_ICON_SOURCE + 1), Vec::new()),
            None
        );
        assert!(
            caption_icon_source(header(MAX_ICON_SOURCE, MAX_ICON_SOURCE), Vec::new()).is_some()
        );
        // Bytes that are no PNG never replace the icon either.
        assert_eq!(caption_icon_source(vec![1, 2, 3], Vec::new()), None);
        assert_eq!(caption_icon_source(Vec::new(), header(16, 16)), None);
    }

    #[test]
    fn fr22_unreadable_foreground_falls_back_to_the_whole_icon() {
        let whole = header(108, 108);
        for foreground in [vec![9, 9], header(MAX_ICON_SOURCE + 1, 8)] {
            let source = caption_icon_source(whole.clone(), foreground).unwrap();
            assert!(source.caption_icon_png.is_empty());
            assert_eq!(source.caption_png(), whole.as_slice());
            assert!(!source.is_logo());
        }
    }

    /// A `side` square icon: a disc of `colour` (0xAARRGGBB, opaque) of `fraction` of the side
    /// across, on transparency, as premultiplied BGRA.
    fn disc(side: u32, colour: u32, fraction: f64) -> Vec<u8> {
        let mut pixels = vec![0u8; (side * side * 4) as usize];
        let middle = f64::from(side) / 2.0;
        let radius = f64::from(side) * fraction / 2.0;
        for y in 0..side {
            for x in 0..side {
                let (dx, dy) = (f64::from(x) + 0.5 - middle, f64::from(y) + 0.5 - middle);
                if dx * dx + dy * dy <= radius * radius {
                    let at = ((y * side + x) * 4) as usize;
                    pixels[at] = (colour & 0xff) as u8;
                    pixels[at + 1] = ((colour >> 8) & 0xff) as u8;
                    pixels[at + 2] = ((colour >> 16) & 0xff) as u8;
                    pixels[at + 3] = 0xff;
                }
            }
        }
        pixels
    }

    /// A band of luminance `luminance` (of 1000) as the app's frame shows it.
    fn band(luminance: u16, tone: CaptionTone) -> f64 {
        background_luminance(
            BandSample {
                fill: None,
                luminance: Some(luminance),
                range: None,
                band: None,
            },
            false,
            tone,
        )
    }

    /// The luminance of the premultiplied BGRA pixel at `at` of `pixels`.
    fn luminance_at(pixels: &[u8], at: usize) -> f64 {
        relative_luminance(straight(&pixels[at..at + 4]))
    }

    /// A `side` square of opaque `colour`, premultiplied BGRA.
    fn square(side: u32, colour: u32) -> Vec<u8> {
        let pixel = [
            (colour & 0xff) as u8,
            ((colour >> 8) & 0xff) as u8,
            ((colour >> 16) & 0xff) as u8,
            0xff,
        ];
        pixel.repeat((side * side) as usize)
    }

    /// Paints `colour` (opaque) over the pixels of the `side` square `pixels` from column
    /// `left` and row `top` to before `right` and `bottom`, as fractions of the side.
    fn paint_rect(pixels: &mut [u8], side: u32, colour: u32, rect: (f64, f64, f64, f64)) {
        let (left, top, right, bottom) = rect;
        let at = |fraction: f64| (fraction * f64::from(side)).round() as u32;
        for y in at(top)..at(bottom) {
            for x in at(left)..at(right) {
                let index = ((y * side + x) * 4) as usize;
                pixels[index] = (colour & 0xff) as u8;
                pixels[index + 1] = ((colour >> 8) & 0xff) as u8;
                pixels[index + 2] = ((colour >> 16) & 0xff) as u8;
                pixels[index + 3] = 0xff;
            }
        }
    }

    /// A launcher icon as Calculator's: a white square, and on it a dark grey calculator with a
    /// white display, `side` square.
    fn calculator(side: u32) -> Vec<u8> {
        let mut icon = square(side, 0xFFFF_FFFF);
        paint_rect(&mut icon, side, 0xFF45_5A64, (0.25, 0.1875, 0.75, 0.8125));
        paint_rect(&mut icon, side, 0xFFFF_FFFF, (0.3125, 0.25, 0.6875, 0.375));
        icon
    }

    #[test]
    fn fr22_a_low_contrast_caption_icon_gets_a_plate() {
        let side = 32;
        let white_logo = disc(side, 0xFFFF_FFFF, 0.6);
        let white_band = band(1000, CaptionTone::DarkGlyphs);
        let dark_band = background_luminance(
            BandSample {
                fill: Some(0xFF20_2020),
                luminance: Some(1000),
                range: None,
                band: None,
            },
            false,
            CaptionTone::LightGlyphs,
        );
        // A white logo on a white title bar: on a plate. The app's own background plate is
        // never put back behind an adaptive icon's logo.
        let icon = TitleIcon::new(white_logo.clone(), side).unwrap();
        assert_eq!(icon.look(white_band, None), IconLook::Plate);
        // The same logo on a dark title bar stands out and is drawn bare, enlarged as before.
        assert_eq!(icon.look(dark_band, None), IconLook::Bare);
        assert_eq!(icon.pixels(IconLook::Bare), white_logo.as_slice());
        // The plate is a grey the white logo stands out against, its corners rounded off.
        let plated = icon.pixels(IconLook::Plate);
        let at = |x: u32, y: u32| ((y * side + x) * 4) as usize;
        let edge = at(16, 1);
        assert_eq!(plated[edge + 3], 0xff, "the plate fills the icon's box");
        assert!(
            contrast_ratio(1.0, luminance_at(plated, edge)) >= PLATE_CONTRAST,
            "a grey the white logo stands out against"
        );
        assert_eq!(plated[at(0, 0) + 3], 0, "its corner is rounded off");
        assert_eq!(plated[at(16, 16)], 0xff, "the logo stays white over it");
        // A dark logo on a dark band: a lighter plate.
        let black_logo = disc(side, 0xFF00_0000, 0.6);
        let icon = TitleIcon::new(black_logo, side).unwrap();
        assert_eq!(icon.look(0.0, None), IconLook::Plate);
        let plated = icon.pixels(IconLook::Plate);
        assert!(contrast_ratio(luminance_at(plated, edge), 0.0) >= PLATE_CONTRAST);
        // Nothing to draw, nothing chosen.
        assert!(TitleIcon::new(Vec::new(), side).is_none());
    }

    #[test]
    fn fr22_a_white_square_icon_whose_picture_stands_out_gets_no_plate() {
        let light = band(1000, CaptionTone::DarkGlyphs);
        let dark = background_luminance(
            BandSample {
                fill: Some(0xFF20_2020),
                ..BandSample::default()
            },
            false,
            CaptionTone::LightGlyphs,
        );
        // High contrast fills the band with the theme's colour, black here.
        let high_contrast = background_luminance(
            BandSample {
                fill: Some(0xFF00_0000),
                ..BandSample::default()
            },
            false,
            CaptionTone::LightGlyphs,
        );
        for side in [16, 24, 32] {
            let pixels = calculator(side);
            let icon = TitleIcon::new(pixels.clone(), side).unwrap();
            // Its square merges into a white band, but the calculator on it stands out.
            for background in [light, dark, high_contrast] {
                assert_eq!(icon.look(background, None), IconLook::Bare, "at {side}");
                assert_eq!(
                    icon.look(background, Some(IconLook::Plate)),
                    IconLook::Bare,
                    "a plate drawn before goes at {side}"
                );
            }
            // Drawn whole, as it is: nothing behind it, nothing around it, not shrunk.
            assert_eq!(icon.pixels(IconLook::Bare), pixels.as_slice());
        }
    }

    #[test]
    fn fr22_an_icon_that_fades_into_the_band_gets_a_borderless_plate() {
        let side = 32;
        let light = band(1000, CaptionTone::DarkGlyphs);
        let at = |x: u32, y: u32| ((y * side + x) * 4) as usize;
        // A white square with a pale grey picture on it: neither stands out on a white band.
        let mut pale = square(side, 0xFFFF_FFFF);
        paint_rect(&mut pale, side, 0xFFE0_E0E0, (0.25, 0.25, 0.75, 0.75));
        let icon = TitleIcon::new(pale.clone(), side).unwrap();
        assert_eq!(icon.look(light, None), IconLook::Plate);
        let plated = icon.pixels(IconLook::Plate);
        // The plate takes the place of the white square: the icon keeps its size and shape,
        // and nothing is drawn around it.
        for (bare, on_plate) in pale.chunks_exact(4).zip(plated.chunks_exact(4)) {
            assert_eq!(bare[3], on_plate[3]);
        }
        let plate = plated[at(0, 0)..at(0, 0) + 4].to_vec();
        for (x, y) in [(0, 0), (31, 0), (0, 31), (31, 31), (16, 2), (2, 16)] {
            assert_eq!(
                &plated[at(x, y)..at(x, y) + 4],
                plate.as_slice(),
                "one flat grey"
            );
        }
        // The picture is unchanged and stands out against the plate.
        assert_eq!(
            &plated[at(16, 16)..at(16, 16) + 4],
            &pale[at(16, 16)..at(16, 16) + 4]
        );
        assert!(
            contrast_ratio(luminance_at(plated, at(16, 16)), luminance_at(&plate, 0))
                >= PLATE_CONTRAST
        );
        // A white square and nothing on it: a plate behind it would never show, so the plate
        // takes its place, one grey, the size of the icon.
        let blank = TitleIcon::new(square(side, 0xFFFF_FFFF), side).unwrap();
        assert_eq!(blank.look(light, None), IconLook::Plate);
        assert_eq!(
            blank.look(band(14, CaptionTone::LightGlyphs), None),
            IconLook::Bare
        );
        let plated = blank.pixels(IconLook::Plate);
        let grey = plated[..4].to_vec();
        assert_eq!(grey[3], 0xff);
        assert!(contrast_ratio(1.0, luminance_at(&grey, 0)) >= PLATE_CONTRAST);
        assert!(plated.chunks_exact(4).all(|pixel| pixel == grey.as_slice()));
        // A white logo on transparency: a rounded plate behind it, one grey, no edge.
        let logo = disc(side, 0xFFFF_FFFF, 0.6);
        let icon = TitleIcon::new(logo.clone(), side).unwrap();
        assert_eq!(icon.look(light, None), IconLook::Plate);
        let plated = icon.pixels(IconLook::Plate);
        let grey = plated[at(3, 16)];
        for (x, y) in [(3, 16), (16, 3), (28, 16), (16, 28), (8, 2), (2, 8)] {
            let pixel = &plated[at(x, y)..at(x, y) + 4];
            if logo[at(x, y) + 3] == 0 && pixel[3] == 0xff {
                assert_eq!(pixel[..3], [grey, grey, grey], "no border at ({x}, {y})");
            }
        }
        // The logo is drawn over it at its own size.
        for (bare, on_plate) in logo.chunks_exact(4).zip(plated.chunks_exact(4)) {
            if bare[3] == 0xff {
                assert_eq!(bare, on_plate);
            }
        }
    }

    #[test]
    fn fr22_an_adaptive_foreground_gets_no_plate_unless_it_vanishes_on_the_band() {
        let side = 32;
        let light = band(1000, CaptionTone::DarkGlyphs);
        let dark = band(14, CaptionTone::LightGlyphs);
        // A blue logo shows on both a white and a dark band.
        let blue = TitleIcon::new(disc(side, 0xFF1A_73E8, 0.8), side).unwrap();
        assert_eq!(blue.look(light, None), IconLook::Bare);
        assert_eq!(blue.look(dark, None), IconLook::Bare);
        // A many-coloured logo shows when most of it stands out, even with a yellow part that
        // does not on white.
        let mut colours = disc(side, 0xFFEA_4335, 0.8);
        for (index, pixel) in colours.chunks_exact_mut(4).enumerate() {
            if pixel[3] == 0xff && index % 4 == 0 {
                pixel[..3].copy_from_slice(&[0x04, 0xBC, 0xFB]);
            }
        }
        let many = TitleIcon::new(colours, side).unwrap();
        assert_eq!(many.look(light, None), IconLook::Bare);
        // A white logo vanishes into a white band only.
        let white = TitleIcon::new(disc(side, 0xFFFF_FFFF, 0.8), side).unwrap();
        assert_eq!(white.look(light, None), IconLook::Plate);
        assert_eq!(white.look(dark, None), IconLook::Bare);
    }

    #[test]
    fn fr22_on_a_dark_band_a_dark_picture_gets_a_plate_and_a_light_one_none() {
        let side = 32;
        let dark = background_luminance(
            BandSample {
                fill: Some(0xFF20_2020),
                ..BandSample::default()
            },
            false,
            CaptionTone::LightGlyphs,
        );
        // Calculator's white square stands out against a dark band.
        let calculator = TitleIcon::new(calculator(side), side).unwrap();
        assert_eq!(calculator.look(dark, None), IconLook::Bare);
        // A dark square with a dark picture vanishes, and takes a lighter plate in place of its
        // square.
        let mut dim = square(side, 0xFF30_3030);
        paint_rect(&mut dim, side, 0xFF0A_0A0A, (0.25, 0.25, 0.75, 0.75));
        let icon = TitleIcon::new(dim.clone(), side).unwrap();
        assert_eq!(icon.look(dark, None), IconLook::Plate);
        let plated = icon.pixels(IconLook::Plate);
        let plate = luminance_at(plated, 0);
        assert!(plate > dark, "lighter than the band");
        let middle = ((16 * side + 16) * 4) as usize;
        assert!(contrast_ratio(plate, luminance_at(plated, middle)) >= PLATE_CONTRAST);
        // A black logo on a dark band: a plate; a white one: none.
        let black = TitleIcon::new(disc(side, 0xFF00_0000, 0.8), side).unwrap();
        assert_eq!(black.look(dark, None), IconLook::Plate);
        let white = TitleIcon::new(disc(side, 0xFFFF_FFFF, 0.8), side).unwrap();
        assert_eq!(white.look(dark, None), IconLook::Bare);
    }

    #[test]
    fn fr22_an_inactive_window_dims_the_icon_and_adds_no_border() {
        use crate::compositor::caption::{
            paint_title_bar, CaptionLayout, CaptionPalette, CaptionState, TitleBarContent,
        };
        let layout = CaptionLayout::new(800, 31, 96, 0);
        let (left, top, side, _) = layout.icon_rect().unwrap();
        let (left, top) = (left as u32, top as u32);
        let pixel = |image: &[u8], x: u32, y: u32| {
            let at = ((y * layout.width + x) * 4) as usize;
            [image[at], image[at + 1], image[at + 2], image[at + 3]]
        };
        let white = 0xFFFF_FFFF;
        let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
        let active = CaptionState {
            active: true,
            ..CaptionState::default()
        };
        let resting = CaptionState::default();
        let light = background_luminance(
            BandSample {
                fill: Some(white),
                ..BandSample::default()
            },
            false,
            CaptionTone::DarkGlyphs,
        );
        // Calculator over a white band: the look does not depend on the window's activation.
        let calculator = TitleIcon::new(calculator(side), side).unwrap();
        let look = calculator.look(light, None);
        assert_eq!(look, IconLook::Bare);
        let content = TitleBarContent {
            fill: Some(white),
            icon: Some(calculator.pixels(look)),
            ..TitleBarContent::default()
        };
        let bright = paint_title_bar(&layout, 96, &palette, &active, &content);
        let faint = paint_title_bar(&layout, 96, &palette, &resting, &content);
        // No border: every pixel of the icon's edge is the band's white, active or not.
        for image in [&bright, &faint] {
            for step in 0..side {
                for (x, y) in [
                    (left + step, top),
                    (left + step, top + side - 1),
                    (left, top + step),
                    (left + side - 1, top + step),
                ] {
                    assert_eq!(pixel(image, x, y), [0xff; 4], "at ({x}, {y})");
                }
            }
        }
        // The picture is dimmed while inactive, and still darker than the band.
        let middle = (left + side / 2, top + side / 2);
        let shown = pixel(&bright, middle.0, middle.1);
        let dimmed = pixel(&faint, middle.0, middle.1);
        assert!(
            dimmed[0] > shown[0] && dimmed[0] < 0xff,
            "{dimmed:?} {shown:?}"
        );
        // A plated logo is dimmed with its plate, and nothing appears around the plate.
        let logo = TitleIcon::new(disc(side, white, 0.9), side).unwrap();
        assert_eq!(logo.look(light, None), IconLook::Plate);
        let content = TitleBarContent {
            fill: Some(white),
            icon: Some(logo.pixels(IconLook::Plate)),
            ..TitleBarContent::default()
        };
        let bright = paint_title_bar(&layout, 96, &palette, &active, &content);
        let faint = paint_title_bar(&layout, 96, &palette, &resting, &content);
        assert_eq!(
            pixel(&faint, left, top),
            [0xff; 4],
            "the rounded corner shows the band"
        );
        let edge = (left + side / 2, top);
        let (plate, dim_plate) = (
            pixel(&bright, edge.0, edge.1),
            pixel(&faint, edge.0, edge.1),
        );
        assert!(
            plate[0] < dim_plate[0] && dim_plate[0] < 0xff,
            "{plate:?} {dim_plate:?}"
        );
        assert_eq!(pixel(&faint, left - 1, edge.1), [0xff; 4]);
    }

    #[test]
    fn fr22_the_plate_follows_the_band_without_flickering_at_the_limit() {
        // Two fifths of the logo's pixels mid grey and the rest white, over a white band.
        let side = 16;
        let mut logo = disc(side, 0xFFFF_FFFF, 1.5);
        let pixels = logo.len() / 4;
        for (index, pixel) in logo.chunks_exact_mut(4).enumerate() {
            if index * 5 < pixels * 2 {
                pixel[..3].copy_from_slice(&[0x80, 0x80, 0x80]);
            }
        }
        // Two fifths stand out: enough for a bare logo, too few to drop a plate already drawn.
        assert!(!needs_plate(&logo, 1.0, false));
        assert!(needs_plate(&logo, 1.0, true));
        // The band turns dark: every white pixel stands out, and the plate goes.
        assert!(!needs_plate(&logo, 0.0, true));
        // A band the window fills is judged by its fill; one never sampled by the glyphs' tone.
        let filled = BandSample {
            fill: Some(0xFF00_0000),
            luminance: Some(900),
            range: None,
            band: None,
        };
        assert_eq!(
            background_luminance(filled, false, CaptionTone::DarkGlyphs),
            0.0
        );
        assert_eq!(
            background_luminance(filled, true, CaptionTone::DarkGlyphs),
            0.9
        );
        let unread = BandSample::default();
        assert_eq!(
            background_luminance(unread, false, CaptionTone::DarkGlyphs),
            1.0
        );
        assert_eq!(
            background_luminance(unread, false, CaptionTone::LightGlyphs),
            0.0
        );
        assert!((contrast_ratio(1.0, 0.0) - 21.0).abs() < 1e-9);
    }
}
