//! Draws a boot animation [`Frame`] into pixels, for a host whose waiting window has no 2D
//! vector API of its own (a Wayland shared memory buffer). Shapes are filled by exact area
//! coverage: each edge adds the area it covers to an accumulation buffer, and a running sum
//! along each row gives how much of every pixel lies inside, which antialiases every edge.
//! Rounded corners and the semicircle are flattened to well under a tenth of a pixel first.

use super::{Command, Frame, Paint, Shape};

/// How far a flattened arc may stray from the true one, in pixels.
const TOLERANCE: f32 = 0.05;

/// Draws frames, keeping its scratch buffers between them.
#[derive(Debug, Default)]
pub struct Rasterizer {
    accumulation: Vec<f32>,
    contours: Vec<Vec<[f32; 2]>>,
}

impl Rasterizer {
    pub fn new() -> Rasterizer {
        Rasterizer::default()
    }

    /// Draws `frame` into `out` (resized to fit) as rows of opaque premultiplied BGRA pixels.
    pub fn draw_into(&mut self, frame: &Frame, out: &mut Vec<u8>) {
        let (width, height) = (frame.size.0 as usize, frame.size.1 as usize);
        let [r, g, b] = frame.background;
        out.clear();
        out.reserve(width * height * 4);
        for _ in 0..width * height {
            out.extend_from_slice(&[b, g, r, 0xFF]);
        }
        for command in &frame.commands {
            self.contours.clear();
            contours_of(command, &mut self.contours);
            fill(
                &mut self.accumulation,
                &self.contours,
                (width, height),
                command.color,
                command.opacity,
                out,
            );
        }
    }
}

/// Draws `frame` into a new buffer of opaque premultiplied BGRA pixels.
pub fn draw(frame: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    Rasterizer::new().draw_into(frame, &mut out);
    out
}

fn place(centre: [f32; 2], rotation: f32, local: [f32; 2]) -> [f32; 2] {
    let (sin, cos) = rotation.sin_cos();
    [
        centre[0] + local[0] * cos - local[1] * sin,
        centre[1] + local[0] * sin + local[1] * cos,
    ]
}

/// The number of pieces an arc of `angle` radians and `radius` pixels is flattened into.
fn pieces(angle: f32, radius: f32) -> usize {
    if radius <= TOLERANCE {
        return 1;
    }
    let step = 2.0 * (1.0 - TOLERANCE / radius).clamp(-1.0, 1.0).acos();
    ((angle / step.max(1e-3)).ceil() as usize).clamp(1, 256)
}

/// An arc around `centre` from angle `from` to `to` (radians, y downwards), appended.
fn arc(points: &mut Vec<[f32; 2]>, centre: [f32; 2], radius: f32, from: f32, to: f32) {
    let n = pieces((to - from).abs(), radius);
    for i in 0..=n {
        let a = from + (to - from) * i as f32 / n as f32;
        points.push([centre[0] + radius * a.cos(), centre[1] + radius * a.sin()]);
    }
}

/// A rounded rectangle centred on 0, clockwise on the screen.
fn round_rect(width: f32, height: f32, radius: f32) -> Vec<[f32; 2]> {
    use std::f32::consts::{FRAC_PI_2, PI};
    let radius = radius.clamp(0.0, width.min(height) / 2.0);
    let (x, y) = (width / 2.0 - radius, height / 2.0 - radius);
    let mut points = Vec::new();
    arc(&mut points, [x, -y], radius, -FRAC_PI_2, 0.0);
    arc(&mut points, [x, y], radius, 0.0, FRAC_PI_2);
    arc(&mut points, [-x, y], radius, FRAC_PI_2, PI);
    arc(&mut points, [-x, -y], radius, PI, PI + FRAC_PI_2);
    points
}

/// The closed contours that cover what `command` paints.
fn contours_of(command: &Command, contours: &mut Vec<Vec<[f32; 2]>>) {
    match (&command.shape, command.paint) {
        (Shape::Polygon(points), _) => contours.push(points.clone()),
        (
            Shape::RoundRect {
                centre,
                rotation,
                width,
                height,
                radius,
            },
            paint,
        ) => {
            let turned = |points: Vec<[f32; 2]>| -> Vec<[f32; 2]> {
                points
                    .into_iter()
                    .map(|p| place(*centre, *rotation, p))
                    .collect()
            };
            match paint {
                Paint::Fill => contours.push(turned(round_rect(*width, *height, *radius))),
                Paint::Stroke(line) => {
                    let half = line / 2.0;
                    contours.push(turned(round_rect(
                        width + line,
                        height + line,
                        radius + half,
                    )));
                    // The inside, wound the other way, so it is left out.
                    if *width > line && *height > line {
                        let mut inner = turned(round_rect(
                            width - line,
                            height - line,
                            (radius - half).max(0.0),
                        ));
                        inner.reverse();
                        contours.push(inner);
                    }
                }
            }
        }
        (
            Shape::HalfDisc {
                centre,
                rotation,
                radius,
                drop,
            },
            _,
        ) => {
            use std::f32::consts::{PI, TAU};
            let mut points = Vec::new();
            arc(&mut points, [0.0, *drop], *radius, PI, TAU);
            contours.push(
                points
                    .into_iter()
                    .map(|p| place(*centre, *rotation, p))
                    .collect(),
            );
        }
    }
}

/// Fills `contours` (non-zero winding, the contours closed) with `color` at `opacity` into
/// `out`, a view of `size` pixels.
fn fill(
    accumulation: &mut Vec<f32>,
    contours: &[Vec<[f32; 2]>],
    size: (usize, usize),
    color: [u8; 3],
    opacity: f32,
    out: &mut [u8],
) {
    let (mut left, mut top, mut right, mut bottom) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for point in contours.iter().flatten() {
        if !point[0].is_finite() || !point[1].is_finite() {
            return;
        }
        left = left.min(point[0]);
        right = right.max(point[0]);
        top = top.min(point[1]);
        bottom = bottom.max(point[1]);
    }
    let x0 = left.floor().max(0.0) as usize;
    let y0 = top.floor().max(0.0) as usize;
    let x1 = (right.ceil().max(0.0) as usize).min(size.0);
    let y1 = (bottom.ceil().max(0.0) as usize).min(size.1);
    if x1 <= x0 || y1 <= y0 || opacity <= 0.0 {
        return;
    }
    let (width, height) = (x1 - x0, y1 - y0);
    // Two spare cells a row: an edge on the right border writes one past it.
    let stride = width + 2;
    accumulation.clear();
    accumulation.resize(stride * height, 0.0);
    let origin = [x0 as f32, y0 as f32];
    for contour in contours {
        for (i, &from) in contour.iter().enumerate() {
            let to = contour[(i + 1) % contour.len()];
            let local = |p: [f32; 2]| [p[0] - origin[0], p[1] - origin[1]];
            line(accumulation, stride, width, height, local(from), local(to));
        }
    }
    let opacity = opacity.min(1.0);
    for y in 0..height {
        let mut sum = 0.0f32;
        let row = &accumulation[y * stride..y * stride + width];
        for (x, cell) in row.iter().enumerate() {
            sum += cell;
            let alpha = sum.abs().min(1.0) * opacity;
            if alpha <= 0.0 {
                continue;
            }
            let at = ((y0 + y) * size.0 + x0 + x) * 4;
            let source = [color[2], color[1], color[0]];
            for c in 0..3 {
                let under = f32::from(out[at + c]);
                out[at + c] = (f32::from(source[c]) * alpha + under * (1.0 - alpha)).round() as u8;
            }
        }
    }
}

/// Adds the signed area one edge covers to each cell of its rows. `from` and `to` are in the
/// box's pixels; what lies left or right of the box counts at its border, so the pixels
/// inside see the same winding.
fn line(
    accumulation: &mut [f32],
    stride: usize,
    width: usize,
    height: usize,
    from: [f32; 2],
    to: [f32; 2],
) {
    if (from[1] - to[1]).abs() <= f32::EPSILON {
        return;
    }
    let (dir, p0, p1) = if from[1] < to[1] {
        (1.0, from, to)
    } else {
        (-1.0, to, from)
    };
    let dxdy = (p1[0] - p0[0]) / (p1[1] - p0[1]);
    let mut x = p0[0];
    if p0[1] < 0.0 {
        x -= p0[1] * dxdy;
    }
    let first = p0[1].max(0.0) as usize;
    let last = (p1[1].ceil().max(0.0) as usize).min(height);
    for y in first..last {
        let row = y * stride;
        let dy = ((y + 1) as f32).min(p1[1]) - (y as f32).max(p0[1]);
        let xnext = x + dxdy * dy;
        let (here, next) = (x.clamp(0.0, width as f32), xnext.clamp(0.0, width as f32));
        let d = dy * dir;
        let (xa, xb) = if here < next {
            (here, next)
        } else {
            (next, here)
        };
        let xa_floor = xa.floor();
        let xa_i = xa_floor as usize;
        let xb_ceil = xb.ceil();
        let xb_i = xb_ceil as usize;
        if xb_i <= xa_i + 1 {
            // The edge stays within one pixel of this row.
            let xm = 0.5 * (here + next) - xa_floor;
            accumulation[row + xa_i] += d - d * xm;
            accumulation[row + xa_i + 1] += d * xm;
        } else {
            let s = (xb - xa).recip();
            let xa_f = xa - xa_floor;
            let a0 = 0.5 * s * (1.0 - xa_f) * (1.0 - xa_f);
            let xb_f = xb - xb_ceil + 1.0;
            let am = 0.5 * s * xb_f * xb_f;
            accumulation[row + xa_i] += d * a0;
            if xb_i == xa_i + 2 {
                accumulation[row + xa_i + 1] += d * (1.0 - a0 - am);
            } else {
                let a1 = s * (1.5 - xa_f);
                accumulation[row + xa_i + 1] += d * (a1 - a0);
                for xi in xa_i + 2..xb_i - 1 {
                    accumulation[row + xi] += d * s;
                }
                let a2 = a1 + (xb_i - xa_i - 3) as f32 * s;
                accumulation[row + xb_i - 1] += d * (1.0 - a2 - am);
            }
            accumulation[row + xb_i] += d * am;
        }
        x = xnext;
    }
}
