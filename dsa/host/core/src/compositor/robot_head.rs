//! The green robot head the window shown while Android starts carries: in its title bar band,
//! on its taskbar or Dock item and as its window icon. That window closes when the app's own
//! window opens, so it does not show the app it was opened for; the robot says that Android
//! is starting.
//!
//! The head is drawn from vector geometry, once, here: a half disc with two antennae and two
//! eyes on a 24 unit grid ([`HEAD`]). Every host draws it from this geometry at the size its
//! window or its shell asks for, so it is sharp at every scale: [`paint`] for the band, at the
//! size of a task window's caption icon at the window's DPI, [`paint_straight`] and [`png`] for
//! the icons a shell keeps, and [`svg`] for a desktop that takes a scalable icon by name.
//!
//! The artwork is Google's, shared under the Creative Commons 3.0 Attribution License, so
//! wherever DSA ships it the attribution ([`ATTRIBUTION`]) goes with it. It is never DSA's own
//! logo or app icon.

/// The robot's green, `#2E9E62`, the boot animation's green, as 0xAARRGGBB.
pub const GREEN: u32 = 0xFF2E_9E62;

/// The robot's green as red, green and blue.
pub const GREEN_RGB: [u8; 3] = [0x2E, 0x9E, 0x62];

/// The attribution the robot's licence asks for, which the README and every open source
/// notice DSA shows carry, in two lines so no paragraph of a settings page runs too wide.
pub const ATTRIBUTION: &str = "The Android robot is reproduced or modified from work created \
     and shared by Google\nand used according to terms described in the Creative Commons 3.0 \
     Attribution License.";

/// The side of the square grid the geometry is given on.
pub const GRID: f64 = 24.0;

/// A point on the grid: x to the right, y downwards.
pub type Point = (f64, f64);

/// The robot head's geometry on a [`GRID`] unit square, its shapes centred in it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RobotHead {
    /// The head: the upper half of a disc of this centre and radius, its flat side at the
    /// centre's height.
    pub head_centre: Point,
    pub head_radius: f64,
    /// The antennae: strokes of [`RobotHead::antenna_width`] with round ends, each from a
    /// point inside the head out to its tip.
    pub antennae: [(Point, Point); 2],
    pub antenna_width: f64,
    /// The eyes: discs of this radius inside the head.
    pub eyes: [Point; 2],
    pub eye_radius: f64,
}

/// The robot head every host draws.
pub const HEAD: RobotHead = RobotHead {
    head_centre: (12.0, 18.45),
    head_radius: 10.6,
    antennae: [((7.6, 10.05), (5.4, 6.25)), ((16.4, 10.05), (18.6, 6.25))],
    antenna_width: 1.5,
    eyes: [(7.9, 14.4), (16.1, 14.4)],
    eye_radius: 1.25,
};

impl RobotHead {
    /// The signed distance from `p` to the head with its antennae, in grid units: negative
    /// inside, positive outside.
    fn body_distance(&self, p: Point) -> f64 {
        let (cx, cy) = self.head_centre;
        let disc = ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt() - self.head_radius;
        // The upper half: below the flat side is outside.
        let half = disc.max(p.1 - cy);
        self.antennae
            .iter()
            .map(|&(from, to)| segment_distance(p, from, to) - self.antenna_width / 2.0)
            .fold(half, f64::min)
    }

    /// The signed distance from `p` to the nearer eye, in grid units.
    fn eye_distance(&self, p: Point) -> f64 {
        self.eyes
            .iter()
            .map(|&(x, y)| ((p.0 - x).powi(2) + (p.1 - y).powi(2)).sqrt() - self.eye_radius)
            .fold(f64::INFINITY, f64::min)
    }

    /// How much of the pixel at (`x`, `y`) of a `side` pixel square the head with its
    /// antennae covers, and how much of it the eyes cover, each from 0 to 1. Each edge is
    /// smoothed over one pixel, at whatever size it is drawn.
    pub fn coverage(&self, side: u32, x: u32, y: u32) -> (f64, f64) {
        let unit = GRID / f64::from(side.max(1));
        let p = ((f64::from(x) + 0.5) * unit, (f64::from(y) + 0.5) * unit);
        let cover = |distance: f64| (0.5 - distance / unit).clamp(0.0, 1.0);
        (cover(self.body_distance(p)), cover(self.eye_distance(p)))
    }
}

/// The distance from `p` to the segment from `a` to `b`.
fn segment_distance(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x, y) = (a.0 + t * dx, a.1 + t * dy);
    ((p.0 - x).powi(2) + (p.1 - y).powi(2)).sqrt()
}

/// One pixel of the head, premultiplied, as blue, green, red and alpha from 0 to 1: green
/// where the head is, the eyes in `eyes` where they are, or cut out of the head when `eyes`
/// is `None`, so what is under the icon shows through them.
fn pixel(side: u32, x: u32, y: u32, eyes: Option<[u8; 3]>) -> [f64; 4] {
    let (body, eye) = HEAD.coverage(side, x, y);
    let channel = |value: u8| f64::from(value) / 255.0;
    let [r, g, b] = GREEN_RGB;
    let green = [
        channel(b) * body,
        channel(g) * body,
        channel(r) * body,
        body,
    ];
    match eyes {
        // The eyes over the head: they stand inside it, so only the head is under them.
        Some([er, eg, eb]) => {
            let keep = 1.0 - eye;
            [
                channel(eb) * eye + green[0] * keep,
                channel(eg) * eye + green[1] * keep,
                channel(er) * eye + green[2] * keep,
                eye + green[3] * keep,
            ]
        }
        None => green.map(|value| value * (1.0 - eye)),
    }
}

fn byte(value: f64) -> u8 {
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

/// The head `side` pixels square, as rows of premultiplied BGRA pixels, as a title bar draws
/// an icon: green, its eyes in `eyes` (the band's background, so they read on a light and on a
/// dark band alike), or cut out when `eyes` is `None`.
pub fn paint(side: u32, eyes: Option<[u8; 3]>) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            pixels.extend(pixel(side, x, y, eyes).map(byte));
        }
    }
    pixels
}

/// The head `side` pixels square, as rows of straight (not premultiplied) BGRA pixels, as a
/// shell's icon takes them, its eyes cut out so the taskbar or the Dock shows through them.
pub fn paint_straight(side: u32) -> Vec<u8> {
    straight_bgra(side, None)
}

/// [`paint_straight`], with the eyes in `eyes` when they are not cut out.
fn straight_bgra(side: u32, eyes: Option<[u8; 3]>) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let [b, g, r, a] = pixel(side, x, y, eyes);
            let straight = |value: f64| if a > 0.0 { value / a } else { 0.0 };
            pixels.extend([straight(b), straight(g), straight(r), a].map(byte));
        }
    }
    pixels
}

/// The head `side` pixels square as a PNG with alpha, for a host that takes an image: its eyes
/// in `eyes` (a title bar's background), or cut out when `eyes` is `None` (a shell's icon).
pub fn png(side: u32, eyes: Option<[u8; 3]>) -> Vec<u8> {
    let mut rgba = straight_bgra(side, eyes);
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    crate::png::encode(
        &crate::png::Rgba {
            width: side,
            height: side,
            pixels: rgba,
        },
        true,
    )
}

/// The head as an SVG image on the [`GRID`], its eyes cut out, for a desktop that takes a
/// scalable icon by name. It is made from the same geometry as every other drawing of it.
pub fn svg() -> String {
    let head = &HEAD;
    let (cx, cy) = head.head_centre;
    let r = head.head_radius;
    let mut body = format!(
        "M{:.2} {cy:.2}A{r:.2} {r:.2} 0 0 1 {:.2} {cy:.2}Z",
        cx - r,
        cx + r
    );
    let e = head.eye_radius;
    for (x, y) in head.eyes {
        body.push_str(&format!(
            "M{:.2} {y:.2}a{e:.2} {e:.2} 0 1 0 {:.2} 0a{e:.2} {e:.2} 0 1 0 {:.2} 0Z",
            x - e,
            2.0 * e,
            -2.0 * e
        ));
    }
    let antennae: String = head
        .antennae
        .iter()
        .map(|&((x1, y1), (x2, y2))| format!("M{x1:.2} {y1:.2}L{x2:.2} {y2:.2}"))
        .collect();
    let [red, green, blue] = GREEN_RGB;
    let colour = format!("#{red:02X}{green:02X}{blue:02X}");
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{g}\" height=\"{g}\" \
         viewBox=\"0 0 {g} {g}\">\
         <path fill=\"{colour}\" fill-rule=\"evenodd\" d=\"{body}\"/>\
         <path fill=\"none\" stroke=\"{colour}\" stroke-width=\"{w:.2}\" \
         stroke-linecap=\"round\" d=\"{antennae}\"/></svg>\n",
        g = GRID,
        w = head.antenna_width,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pixel of a `side` square nearest the grid point `p`.
    fn at(side: u32, p: Point) -> (u32, u32) {
        let scale = f64::from(side) / GRID;
        ((p.0 * scale) as u32, (p.1 * scale) as u32)
    }

    fn bgra(pixels: &[u8], side: u32, (x, y): (u32, u32)) -> [u8; 4] {
        let i = ((y * side + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    #[test]
    fn fr7_robot_head_is_green_with_eyes_antennae_and_a_flat_chin() {
        let [r, g, b] = GREEN_RGB;
        for side in [16, 20, 24, 32, 48, 64, 256] {
            let pixels = paint(side, Some([0x20, 0x20, 0x20]));
            assert_eq!(pixels.len(), (side * side * 4) as usize);
            // The head between the eyes is the robot's green.
            let face = bgra(&pixels, side, at(side, (12.0, 13.0)));
            assert_eq!(face, [b, g, r, 255], "{side}");
            // Each eye is the colour it was given; at the smallest sizes an eye is less than
            // two pixels wide, so its pixel is mostly that colour.
            for eye in HEAD.eyes {
                let pixel = bgra(&pixels, side, at(side, eye));
                if side >= 24 {
                    assert_eq!(pixel, [0x20, 0x20, 0x20, 255], "{side}");
                } else {
                    assert!(pixel[1] < 0x80 && pixel[3] == 255, "{side}: {pixel:?}");
                }
            }
            // Below the chin and in the corners nothing is drawn.
            assert_eq!(bgra(&pixels, side, at(side, (12.0, 21.5)))[3], 0, "{side}");
            assert_eq!(bgra(&pixels, side, (0, 0))[3], 0, "{side}");
            assert_eq!(bgra(&pixels, side, (side - 1, side - 1))[3], 0, "{side}");
        }
        // The antennae reach above the head.
        let side = 96;
        let pixels = paint(side, None);
        for (_, tip) in HEAD.antennae {
            assert!(bgra(&pixels, side, at(side, tip))[3] > 200);
        }
        // Without an eye colour the eyes are holes the background shows through.
        assert_eq!(bgra(&pixels, side, at(side, HEAD.eyes[0]))[3], 0);
    }

    #[test]
    fn fr7_robot_head_is_symmetric_and_centred() {
        let side = 64;
        let pixels = paint(side, None);
        let mut top = side;
        let mut bottom = 0;
        for y in 0..side {
            for x in 0..side {
                let left = bgra(&pixels, side, (x, y));
                let right = bgra(&pixels, side, (side - 1 - x, y));
                assert!(left[3].abs_diff(right[3]) <= 1, "{x} {y}");
                if left[3] > 0 {
                    top = top.min(y);
                    bottom = bottom.max(y);
                }
            }
        }
        // The space above and below it differs by a pixel at most.
        assert!(
            (top as i32 - (side - 1 - bottom) as i32).abs() <= 1,
            "{top} {bottom}"
        );
    }

    #[test]
    fn fr7_robot_head_icons_come_from_the_same_geometry() {
        let side = 32;
        let straight = paint_straight(side);
        let premultiplied = paint(side, None);
        for (s, p) in straight.chunks_exact(4).zip(premultiplied.chunks_exact(4)) {
            assert_eq!(s[3], p[3]);
            if s[3] == 255 {
                assert_eq!(s, p);
            }
        }
        let image = crate::png::decode(&png(side, None)).expect("a PNG");
        assert_eq!((image.width, image.height), (side, side));
        // With eyes given, the PNG is the band's drawing: the same pixels, as RGBA.
        let eyes = [0x20, 0x30, 0x40];
        let band = paint(side, Some(eyes));
        let image = crate::png::decode(&png(side, Some(eyes))).expect("a PNG");
        for (rgba, bgra) in image.pixels.chunks_exact(4).zip(band.chunks_exact(4)) {
            if bgra[3] == 255 {
                assert_eq!(
                    [rgba[2], rgba[1], rgba[0], rgba[3]],
                    [bgra[0], bgra[1], bgra[2], 255]
                );
            }
        }
        let svg = svg();
        assert!(svg.starts_with("<svg") && svg.contains("#2E9E62"));
        assert!(svg.contains("evenodd") && svg.contains("stroke-linecap=\"round\""));
        assert!(ATTRIBUTION.contains("Creative Commons 3.0 Attribution License"));
        assert_eq!(GREEN & 0x00FF_FFFF, 0x2E_9E62);
    }
}
