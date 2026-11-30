//! The filled outline kinds of the boot animation: each is `n` radii by angle (radius `i` at
//! `i / n` of a turn), so any two of them morph point by point. The kinds and their formulas
//! are the animation's vocabulary; which kind is drawn where, how large and when is the data.

use std::f64::consts::{PI, TAU};

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

fn polar(n: usize, f: impl Fn(f64) -> f64) -> Vec<f64> {
    (0..n).map(|i| f(i as f64 / n as f64 * TAU)).collect()
}

/// The radii of a shape given by points on its edge: the farthest point in each direction,
/// with the directions no point fell in filled from their neighbours.
fn from_points(n: usize, points: &[(f64, f64)]) -> Vec<f64> {
    let mut r = vec![0.0f64; n];
    for &(x, y) in points {
        let a = (y.atan2(x) + TAU) % TAU;
        let i = ((a / TAU * n as f64).round() as usize) % n;
        r[i] = r[i].max(x.hypot(y));
    }
    for _ in 0..4 {
        for i in 0..n {
            if r[i] == 0.0 {
                r[i] = (r[(i + n - 1) % n] + r[(i + 1) % n]) / 2.0;
            }
        }
    }
    r
}

/// `count + 1` points of `f` from 0 to 1.
fn segment(count: usize, f: impl Fn(f64) -> (f64, f64)) -> Vec<(f64, f64)> {
    (0..=count).map(|i| f(i as f64 / count as f64)).collect()
}

/// Points on the edge of a rounded rectangle centred on 0.
fn round_rect_points(w: f64, h: f64, rad: f64) -> Vec<(f64, f64)> {
    let mut points = Vec::new();
    let (x, y) = (w / 2.0 - rad, h / 2.0 - rad);
    for (cx, cy, a0) in [
        (x, -y, -PI / 2.0),
        (x, y, 0.0),
        (-x, y, PI / 2.0),
        (-x, -y, PI),
    ] {
        points.extend(segment(30, |u| {
            (
                cx + rad * (a0 + u * PI / 2.0).cos(),
                cy + rad * (a0 + u * PI / 2.0).sin(),
            )
        }));
    }
    for i in 0..4 {
        let a = points[i * 31 + 30];
        let b = points[((i + 1) % 4) * 31];
        points.extend(segment(40, |u| (lerp(a.0, b.0, u), lerp(a.1, b.1, u))));
    }
    points
}

/// The stretch of a `pill<k>` kind: a pill `k` times as long as it is high.
fn pill_stretch(name: &str) -> Option<f64> {
    let digits = name.strip_prefix("pill")?;
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (digits, None),
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(whole) || fraction.is_some_and(|f| !all_digits(f)) {
        return None;
    }
    digits.parse().ok()
}

/// The `n` radii of the outline kind `name`, or `None` when no outline kind has that name.
pub(super) fn radii(name: &str, n: usize) -> Option<Vec<f64>> {
    if let Some(k) = pill_stretch(name) {
        return (k >= 1.0).then(|| from_points(n, &round_rect_points(2.0, 2.0 / k, 1.0 / k)));
    }
    Some(match name {
        "circle" => polar(n, |_| 1.0),
        "scallop" => polar(n, |a| 0.9 + 0.1 * (9.0 * a).cos()),
        "flower" => polar(n, |a| 0.82 + 0.18 * (8.0 * a).cos()),
        "cloud" => polar(n, |a| 0.86 + 0.14 * (6.0 * a).cos()),
        "clover" => polar(n, |a| 0.6 + 0.4 * (2.0 * a).cos().abs().powf(0.8)),
        "bean" => polar(n, |a| 0.7 + 0.3 * a.cos().abs()),
        "rsquare" => from_points(n, &round_rect_points(1.6, 1.6, 0.42)),
        "tri" => {
            let mut points = Vec::new();
            for k in 0..3 {
                let a0 = -PI / 2.0 + k as f64 * 2.0944;
                let a1 = a0 + 2.0944;
                points.extend(segment(80, |u| {
                    let s = 0.8 + 0.2 * (u * PI).sin();
                    (
                        lerp(a0.cos(), a1.cos(), u) * s,
                        lerp(a0.sin(), a1.sin(), u) * s + 0.1,
                    )
                }));
            }
            from_points(n, &points)
        }
        "fan" => {
            let mut points = segment(80, |u| {
                (
                    -0.62 + 1.5 * (u * PI / 2.0).cos(),
                    -0.62 + 1.5 * (u * PI / 2.0).sin(),
                )
            });
            points.extend(segment(80, |u| (-0.62, lerp(0.88, -0.62, u))));
            points.extend(segment(80, |u| (lerp(-0.62, 0.88, u), -0.62)));
            from_points(n, &points)
        }
        "leaf" => polar(n, |a| {
            let c = (a - 0.5).cos();
            0.62 + 0.38 * c * c
        }),
        _ => return None,
    })
}
