//! The boot animation the waiting window shows while Android starts, as a list of drawing
//! commands for each frame.
//!
//! The motion is data: every number of it (the beat, the hop, the slots, each actor's keys,
//! the kinds, sizes and colours of both themes, the knocks, the seed, the field, the hero and
//! the loop) is `assets/boot-animation.json`, embedded here and read once. This module only
//! knows the kinds (`line`, `half` and the filled outlines of [`outline`]) and the rules: how
//! an actor hops between its keys, how a change of kind swaps or morphs, where the outline
//! actor knocks the others and how they spring back, how the field pops in waves and clears,
//! and how the loop closes. `tools/boot-animation-preview/` holds the same rules in
//! JavaScript, to see an edit of the file before it is built; the two must agree.
//!
//! [`BootAnimation::frame`] is a pure function of the time, the view in device pixels, the
//! DPI and the theme. A host draws the commands with its own 2D API, or has [`raster`] draw
//! them into pixels, and runs a timer only while [`BootAnimation::frame_interval`] says so.

use std::collections::{BTreeMap, HashMap};
use std::f64::consts::{PI, TAU};
use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;

mod outline;
pub mod raster;

/// The animation file, as the build embeds it.
pub const SOURCE: &str = include_str!("../../assets/boot-animation.json");

/// The longest edge a filled outline gets, in device pixels: a larger outline gets more points
/// between its radii, so it stays smooth at any size and DPI.
pub const MAX_EDGE: f64 = 1.5;

/// At most this many points between two radii of an outline.
pub const MAX_SPLIT: usize = 8;

/// Where the flat side of a semicircle lies below the actor's centre, as a share of its
/// radius: in the cluster, the semicircle of Android's mark.
const HALF_DROP_CLUSTER: f64 = 0.21;

/// The same in the field, where a semicircle has the geometry of a filled outline: a unit
/// circle's upper half whose diameter lies 0.42 below the centre.
const HALF_DROP_FIELD: f64 = 0.42;

// ---------------------------------------------------------------------------------------
// The file
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    schema: u32,
    #[serde(rename = "loop")]
    loop_length: f64,
    frame_rate: u32,
    design_box: f64,
    outline_points: usize,
    palette: Palette,
    cluster: Cluster,
    knock: KnockRules,
    timeline: Timeline,
    seed: Seed,
    field: Field,
    hero: Hero,
    home: Home,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Palette {
    light: BTreeMap<String, String>,
    dark: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cluster {
    scale: f64,
    line_width: f64,
    beat: f64,
    hop: f64,
    beats: f64,
    slots: BTreeMap<String, [f64; 2]>,
    actors: Vec<ActorFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActorFile {
    name: String,
    keys: Vec<KeyFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyFile {
    beat: f64,
    slot: String,
    kind: String,
    w: f64,
    h: f64,
    turn: f64,
    color: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct KnockRules {
    by: String,
    step: f64,
    reach: f64,
    long_bar: f64,
    power: f64,
    long_power: f64,
    spin: f64,
    long_spin: f64,
    min_cross: f64,
    cross: f64,
    rise: f64,
    lasts: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Timeline {
    seed: f64,
    field: f64,
    hero: f64,
    clear: f64,
    home: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Seed {
    color: String,
    kind: String,
    morph: String,
    twin: String,
    size: f64,
    breath: f64,
    turn: f64,
    morph_end: f64,
    split_end: f64,
    main_offset: [f64; 2],
    main_shrink: f64,
    twin_offset: [f64; 2],
    twin_size: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    pop: f64,
    overshoot: f64,
    first_delay: f64,
    spread: f64,
    wave_y_weight: f64,
    travel_from: f64,
    settle_turn: f64,
    bob_speed: f64,
    bob: f64,
    sway_speed: f64,
    sway: f64,
    wobble_step: f64,
    wobble_wrap: f64,
    clear_stagger: f64,
    clear_duration: f64,
    seed_back_from: f64,
    items: Vec<FieldItem>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldItem {
    kind: String,
    color: String,
    x: f64,
    y: f64,
    size: f64,
    turn: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Hero {
    color: String,
    pop: f64,
    overshoot: f64,
    clear_from: f64,
    clear_duration: f64,
    size: f64,
    y: f64,
    spin: f64,
    waves: Vec<Wave>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wave {
    amplitude: f64,
    lobes: f64,
    speed: f64,
    wave: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Home {
    overshoot: f64,
    seed_fade: f64,
}

// ---------------------------------------------------------------------------------------
// What a frame is
// ---------------------------------------------------------------------------------------

/// The geometry of one drawing command, in the view's device pixels (y grows downwards).
#[derive(Debug, Clone, PartialEq)]
pub enum Shape {
    /// A closed polygon, its points in order.
    Polygon(Vec<[f32; 2]>),
    /// A rounded rectangle `width` by `height` with corners of `radius`, centred on `centre`
    /// and turned by `rotation` radians (clockwise on the screen).
    RoundRect {
        centre: [f32; 2],
        rotation: f32,
        width: f32,
        height: f32,
        radius: f32,
    },
    /// An exact semicircle of `radius`: the upper half of the circle centred `drop` below
    /// `centre`, closed by its diameter, turned by `rotation` radians around `centre`.
    HalfDisc {
        centre: [f32; 2],
        rotation: f32,
        radius: f32,
        drop: f32,
    },
}

/// How a shape is painted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Paint {
    Fill,
    /// Its outline, this many device pixels wide, centred on the edge.
    Stroke(f32),
}

/// One drawing command: a shape, how it is painted, its colour (`[r, g, b]`, sRGB) and its
/// opacity (0 to 1).
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub shape: Shape,
    pub paint: Paint,
    pub color: [u8; 3],
    pub opacity: f32,
}

/// One frame: the view it is for, its opaque background and its commands, back to front.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub size: (u32, u32),
    pub dpi: u32,
    pub background: [u8; 3],
    pub commands: Vec<Command>,
}

/// A contact of the outline actor with another: when, the push in design units, the turn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Knock {
    pub at: f64,
    pub push: (f64, f64),
    pub spin: f64,
}

// ---------------------------------------------------------------------------------------
// The animation
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Key {
    t: f64,
    x: f64,
    y: f64,
    kind: String,
    w: f64,
    h: f64,
    r: f64,
    color: String,
}

#[derive(Debug, Clone)]
struct Actor {
    name: String,
    keys: Vec<Key>,
    knocks: Vec<Knock>,
}

/// Where an actor is between two keys.
struct Hop<'a> {
    a: &'a Key,
    b: &'a Key,
    u: f64,
    x: f64,
    y: f64,
    r: f64,
}

/// The animation, read and checked.
#[derive(Debug, Clone)]
pub struct BootAnimation {
    file: File,
    actors: Vec<Actor>,
    outlines: HashMap<String, Vec<f64>>,
    /// Each field item's distance from the first (where the waves start) and its wobble.
    field: Vec<(f64, f64)>,
    max_dist: f64,
    end: f64,
    light: HashMap<String, [u8; 3]>,
    dark: HashMap<String, [u8; 3]>,
}

fn clamp01(x: f64) -> f64 {
    x.clamp(0.0, 1.0)
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Ease in and out, cubic.
fn io(t: f64) -> f64 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Ease out with an overshoot of `k`.
fn back(t: f64, k: f64) -> f64 {
    1.0 + (k + 1.0) * (t - 1.0).powi(3) + k * (t - 1.0).powi(2)
}

fn in3(t: f64) -> f64 {
    t * t * t
}

fn hex(text: &str) -> Option<[u8; 3]> {
    let digits = text.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

fn is_outline(kind: &str) -> bool {
    kind != "line" && kind != "half"
}

fn known_kind(kind: &str) -> bool {
    !is_outline(kind) || outline::radii(kind, 8).is_some()
}

/// The embedded animation, read once. An error says what is wrong with the file.
pub fn embedded() -> Result<&'static BootAnimation, &'static str> {
    static ANIMATION: OnceLock<Result<BootAnimation, String>> = OnceLock::new();
    ANIMATION
        .get_or_init(|| BootAnimation::parse(SOURCE))
        .as_ref()
        .map_err(|why| why.as_str())
}

impl BootAnimation {
    /// Reads an animation file, or says what is wrong with it and where.
    pub fn parse(text: &str) -> Result<BootAnimation, String> {
        let file: File =
            serde_json::from_str(text).map_err(|why| format!("not a boot animation: {why}"))?;
        validate(&file)?;
        let colors = |theme: &BTreeMap<String, String>| {
            theme
                .iter()
                .map(|(name, text)| (name.clone(), hex(text).unwrap_or([0, 0, 0])))
                .collect::<HashMap<_, _>>()
        };
        let light = colors(&file.palette.light);
        let dark = colors(&file.palette.dark);
        let cluster = &file.cluster;
        let mut actors: Vec<Actor> = cluster
            .actors
            .iter()
            .map(|actor| Actor {
                name: actor.name.clone(),
                keys: actor
                    .keys
                    .iter()
                    .map(|k| Key {
                        t: k.beat * cluster.beat,
                        x: cluster.slots[&k.slot][0],
                        y: cluster.slots[&k.slot][1],
                        kind: k.kind.clone(),
                        w: k.w,
                        h: k.h,
                        r: k.turn,
                        color: k.color.clone(),
                    })
                    .collect(),
                knocks: Vec::new(),
            })
            .collect();
        let end = cluster.beats * cluster.beat;
        let mut outlines = HashMap::new();
        let n = file.outline_points;
        let mut want = |kind: &str| {
            if is_outline(kind) && !outlines.contains_key(kind) {
                if let Some(radii) = outline::radii(kind, n) {
                    outlines.insert(kind.to_string(), radii);
                }
            }
        };
        for actor in &actors {
            for key in &actor.keys {
                want(&key.kind);
            }
        }
        for kind in [&file.seed.kind, &file.seed.morph, &file.seed.twin] {
            want(kind);
        }
        for item in &file.field.items {
            want(&item.kind);
        }
        let knocks = find_knocks(&file, &actors, end);
        for (actor, knocks) in actors.iter_mut().zip(knocks) {
            actor.knocks = knocks;
        }
        let first = &file.field.items[0];
        let field: Vec<(f64, f64)> = file
            .field
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let dist = (item.x - first.x).hypot((item.y - first.y) * file.field.wave_y_weight);
                let wob = (i as f64 * file.field.wobble_step) % file.field.wobble_wrap;
                (dist, wob)
            })
            .collect();
        let max_dist = field.iter().map(|(d, _)| *d).fold(f64::MIN, f64::max);
        Ok(BootAnimation {
            file,
            actors,
            outlines,
            field,
            max_dist,
            end,
            light,
            dark,
        })
    }

    /// One turn of the loop.
    pub fn loop_length(&self) -> Duration {
        Duration::from_secs_f64(self.file.loop_length)
    }

    /// The seconds into the loop shown `elapsed` after the window opened: the first frame,
    /// held still, with animations turned off.
    pub fn time_at(&self, elapsed: Duration, reduce_motion: bool) -> f64 {
        if reduce_motion {
            0.0
        } else {
            elapsed.as_secs_f64() % self.file.loop_length
        }
    }

    /// How long until the next frame, or `None` when none is drawn: animations are turned off
    /// (the first frame stands still), or the window cannot be seen.
    pub fn frame_interval(&self, reduce_motion: bool, visible: bool) -> Option<Duration> {
        (!reduce_motion && visible)
            .then(|| Duration::from_secs_f64(1.0 / f64::from(self.file.frame_rate)))
    }

    /// The background of the theme (`dark` for the night one), `[r, g, b]`.
    pub fn background(&self, dark: bool) -> [u8; 3] {
        self.color("background", dark)
    }

    /// Where the outline actor knocked `actor`, in the order it happened.
    pub fn knocks(&self, actor: &str) -> &[Knock] {
        self.actors
            .iter()
            .find(|a| a.name == actor)
            .map(|a| a.knocks.as_slice())
            .unwrap_or(&[])
    }

    fn color(&self, name: &str, dark: bool) -> [u8; 3] {
        let theme = if dark { &self.dark } else { &self.light };
        theme.get(name).copied().unwrap_or([0, 0, 0])
    }

    fn outline(&self, kind: &str) -> &[f64] {
        self.outlines.get(kind).map(Vec::as_slice).unwrap_or(&[])
    }

    fn hop<'a>(&self, keys: &'a [Key], t: f64) -> Hop<'a> {
        hop(keys, t, self.file.cluster.hop)
    }

    /// The knocks' sum on `actor` at `t`: the push in design units and the extra turn.
    fn knock(&self, actor: &Actor, t: f64) -> (f64, f64, f64) {
        let rules = &self.file.knock;
        let (mut x, mut y, mut r) = (0.0, 0.0, 0.0);
        for hit in &actor.knocks {
            let tau = t - hit.at;
            if tau <= 0.0 || tau > rules.lasts {
                continue;
            }
            // Up to 1 fast, then settles smoothly.
            let e = tau * rules.rise * (1.0 - tau * rules.rise).exp();
            x += hit.push.0 * e;
            y += hit.push.1 * e;
            r += hit.spin * e;
        }
        (x, y, r)
    }

    /// The frame at `t` seconds into the loop, for a view of `size` device pixels on a monitor
    /// of `dpi`, in the dark theme or not. Everything scales with the view's shorter side, so
    /// the same window at any DPI shows the same picture, drawn with its own pixels.
    pub fn frame(&self, t: f64, size: (u32, u32), dpi: u32, dark: bool) -> Frame {
        let mut draw = Draw {
            animation: self,
            dark,
            unit: f64::from(size.0.min(size.1)) / self.file.design_box,
            commands: Vec::new(),
        };
        let file = &self.file;
        let s = file.cluster.scale;
        let unit = draw.unit;
        let (cx, cy) = (f64::from(size.0) / 2.0, f64::from(size.1) / 2.0);
        let (hx, hy) = (cx, cy);
        let tl = &file.timeline;
        let end = self.end;
        let (gather, seed_at, field_at, hero_at, clear_at, home_at) = (
            end,
            end + tl.seed,
            end + tl.field,
            end + tl.hero,
            end + tl.clear,
            end + tl.home,
        );
        let seed = &file.seed;
        let seed_color = self.color(&seed.color, dark);
        if t < seed_at || t >= home_at {
            // The cluster, or the cluster popping back out of the seed at the end of the loop.
            let home_u = clamp01((t - home_at) / (file.loop_length - home_at));
            let out_of_seed = if t >= home_at {
                back(home_u, file.home.overshoot)
            } else {
                1.0
            };
            let into_seed = if t >= gather && t < seed_at {
                io(clamp01((t - gather) / (seed_at - gather)))
            } else {
                0.0
            };
            let k = if t >= home_at {
                out_of_seed
            } else {
                1.0 - into_seed
            };
            let tt = if t >= home_at { 0.0 } else { t.min(end) };
            for actor in &self.actors {
                draw.actor(actor, tt, k.max(0.0), (cx, cy));
            }
            let seed_s = if t >= home_at {
                1.0 - clamp01(home_u * file.home.seed_fade)
            } else {
                into_seed
            };
            if seed_s > 0.01 {
                draw.outline(
                    self.outline(&seed.kind),
                    seed.size * s * io(seed_s) * unit,
                    (cx, cy),
                    0.0,
                    seed_color,
                );
            }
        } else if t < field_at {
            // The seed: it turns into its morph, splits in two, and comes back.
            let u = (t - seed_at) / (field_at - seed_at);
            let from = self.outline(&seed.kind);
            let to = self.outline(&seed.morph);
            let twin = self.outline(&seed.twin);
            let mix = |a: &[f64], b: &[f64], w: f64| -> Vec<f64> {
                a.iter().zip(b).map(|(a, b)| lerp(*a, *b, w)).collect()
            };
            let (rad, two) = if u < seed.morph_end {
                (mix(from, to, io(u / seed.morph_end)), 0.0)
            } else if u < seed.split_end {
                (
                    to.to_vec(),
                    io((u - seed.morph_end) / (seed.split_end - seed.morph_end)),
                )
            } else {
                let home = io((u - seed.split_end) / (1.0 - seed.split_end));
                (mix(to, from, home), 1.0 - home)
            };
            let breath = seed.size + seed.breath * (u * PI).sin();
            if two > 0.0 {
                draw.outline(
                    &mix(&rad, twin, two),
                    breath * s * (1.0 - seed.main_shrink * two) * unit,
                    (
                        cx + seed.main_offset[0] * unit * two,
                        cy + seed.main_offset[1] * unit * two,
                    ),
                    u * seed.turn,
                    seed_color,
                );
                draw.outline(
                    twin,
                    breath * s * seed.twin_size * two * unit,
                    (
                        cx + seed.twin_offset[0] * unit * two,
                        cy + seed.twin_offset[1] * unit * two,
                    ),
                    0.0,
                    seed_color,
                );
            } else {
                draw.outline(&rad, breath * s * unit, (cx, cy), u * seed.turn, seed_color);
            }
        }
        if t >= field_at && t < home_at {
            // The field pops in waves from the seed, holds, then clears in reverse.
            let f = &file.field;
            let clear_u = clamp01((t - clear_at) / (home_at - clear_at));
            for (i, (item, &(dist, wob))) in f.items.iter().zip(&self.field).enumerate() {
                let first = i == 0;
                let delay = if first {
                    0.0
                } else {
                    f.first_delay + dist / self.max_dist * f.spread
                };
                let p = clamp01((t - field_at - delay) / f.pop);
                let gone = clamp01(
                    (clear_u - (1.0 - dist / self.max_dist) * f.clear_stagger) / f.clear_duration,
                );
                let sc = back(p, f.overshoot) * (1.0 - in3(gone));
                if sc <= 0.005 {
                    continue;
                }
                // The first item is the seed itself: it travels from the centre to its place.
                let (tx, ty) = (cx + item.x * hx, cy + item.y * hy);
                let m = if first { io(p) } else { 1.0 };
                let x = if first { lerp(cx, tx, m) } else { tx };
                let y = if first { lerp(cy, ty, m) } else { ty }
                    + (t * f.bob_speed + wob).sin() * f.bob * unit;
                let size = if first {
                    lerp(f.travel_from * s, item.size, m)
                } else {
                    item.size
                } * sc
                    * unit;
                let rot = item.turn
                    + (1.0 - clamp01(p)) * f.settle_turn
                    + (t * f.sway_speed + wob).sin() * f.sway;
                let color = self.color(&item.color, dark);
                if item.kind == "half" {
                    draw.half(size, HALF_DROP_FIELD, (x, y), rot, color);
                } else {
                    draw.outline(self.outline(&item.kind), size, (x, y), rot, color);
                }
            }
            // The hero, last, breathing in the middle.
            let h = &file.hero;
            let hp = clamp01((t - hero_at) / h.pop);
            let hout = clamp01((clear_u - h.clear_from) / h.clear_duration);
            let hs = back(hp, h.overshoot) * (1.0 - in3(hout));
            if hs > 0.005 {
                let n = file.outline_points;
                let blob: Vec<f64> = (0..n)
                    .map(|i| {
                        let a = i as f64 / n as f64 * TAU;
                        let mut r = 1.0;
                        for w in &h.waves {
                            let x = w.lobes * a + t * w.speed;
                            r += w.amplitude * if w.wave == "cos" { x.cos() } else { x.sin() };
                        }
                        r
                    })
                    .collect();
                draw.outline(
                    &blob,
                    h.size * hs * unit,
                    (cx, cy + h.y * hy),
                    t * h.spin,
                    self.color(&h.color, dark),
                );
            }
            // As the field clears, the seed grows back in the middle for the cluster to come
            // out of.
            if clear_u > f.seed_back_from {
                draw.outline(
                    self.outline(&seed.kind),
                    seed.size
                        * s
                        * io((clear_u - f.seed_back_from) / (1.0 - f.seed_back_from))
                        * unit,
                    (cx, cy),
                    0.0,
                    seed_color,
                );
            }
        }
        Frame {
            size,
            dpi,
            background: self.background(dark),
            commands: draw.commands,
        }
    }
}

fn hop(keys: &[Key], t: f64, hop_length: f64) -> Hop<'_> {
    let mut i = keys.len() - 2;
    for j in 0..keys.len() - 1 {
        if t < keys[j + 1].t {
            i = j;
            break;
        }
    }
    let (a, b) = (&keys[i], &keys[i + 1]);
    let dur = hop_length.min(b.t - a.t);
    let u = io(clamp01((t - (b.t - dur)) / dur));
    Hop {
        a,
        b,
        u,
        x: lerp(a.x, b.x, u),
        y: lerp(a.y, b.y, u),
        r: lerp(a.r, b.r, u),
    }
}

/// Wherever the outline actor touches another (as the long bar sweeps through, or the pill
/// slides past), that one is pushed away from it: mostly across the bar's long side, a little
/// along its growth. The contacts are found once, by sampling the cluster.
fn find_knocks(file: &File, actors: &[Actor], end: f64) -> Vec<Vec<Knock>> {
    let rules = &file.knock;
    let hop_length = file.cluster.hop;
    let mut hits = vec![Vec::new(); actors.len()];
    let mut touching = vec![false; actors.len()];
    let Some(by) = actors.iter().find(|a| a.name == rules.by) else {
        return hits;
    };
    let mut ts = 0.0;
    while ts <= end {
        let q = hop(&by.keys, ts, hop_length);
        let bw = lerp(q.a.w, q.b.w, q.u) / 2.0 + rules.reach;
        let bh = lerp(q.a.h, q.b.h, q.u) / 2.0 + rules.reach;
        for (n, actor) in actors.iter().enumerate() {
            if actor.name == rules.by {
                continue;
            }
            let p = hop(&actor.keys, ts, hop_length);
            let r = lerp(p.a.w, p.b.w, p.u);
            let (dx, dy) = (p.x - q.x, p.y - q.y);
            let inside = dx.abs() < bw + r && dy.abs() < bh + r;
            if inside && !touching[n] {
                let nx = dx / (bw + r);
                let mut ny = dy / (bh + r);
                if ny.abs() < rules.min_cross {
                    ny = if dy >= 0.0 { rules.cross } else { -rules.cross };
                }
                let len = nx.hypot(ny);
                let len = if len == 0.0 { 1.0 } else { len };
                let long = bw > rules.long_bar;
                let power = if long { rules.long_power } else { rules.power };
                let spin = if long { rules.long_spin } else { rules.spin };
                hits[n].push(Knock {
                    at: ts,
                    push: (nx / len * power, ny / len * power),
                    spin: if nx > 0.0 { spin } else { -spin },
                });
            }
            touching[n] = inside;
        }
        ts += rules.step;
    }
    hits
}

/// Builds one frame's commands.
struct Draw<'a> {
    animation: &'a BootAnimation,
    dark: bool,
    unit: f64,
    commands: Vec<Command>,
}

fn place(centre: (f64, f64), rotation: f64, local: (f64, f64)) -> [f32; 2] {
    let (sin, cos) = rotation.sin_cos();
    [
        (centre.0 + local.0 * cos - local.1 * sin) as f32,
        (centre.1 + local.0 * sin + local.1 * cos) as f32,
    ]
}

impl Draw<'_> {
    fn push(&mut self, shape: Shape, paint: Paint, color: [u8; 3]) {
        self.commands.push(Command {
            shape,
            paint,
            color,
            opacity: 1.0,
        });
    }

    /// A filled outline of `radii` scaled to `size` pixels, centred and turned.
    fn outline(
        &mut self,
        radii: &[f64],
        size: f64,
        centre: (f64, f64),
        rotation: f64,
        color: [u8; 3],
    ) {
        let n = radii.len();
        if size <= 0.0 || n == 0 {
            return;
        }
        let largest = radii.iter().copied().fold(0.0, f64::max);
        let longest = largest * size * TAU / n as f64;
        let split = ((longest / MAX_EDGE).ceil() as usize).clamp(1, MAX_SPLIT);
        let mut points = Vec::with_capacity(n * split);
        for i in 0..n {
            for j in 0..split {
                let f = j as f64 / split as f64;
                let a = (i as f64 + f) / n as f64 * TAU;
                let r = lerp(radii[i], radii[(i + 1) % n], f) * size;
                points.push(place(centre, rotation, (r * a.cos(), r * a.sin())));
            }
        }
        self.push(Shape::Polygon(points), Paint::Fill, color);
    }

    fn half(&mut self, radius: f64, drop: f64, centre: (f64, f64), rotation: f64, color: [u8; 3]) {
        if radius <= 0.0 {
            return;
        }
        self.push(
            Shape::HalfDisc {
                centre: [centre.0 as f32, centre.1 as f32],
                rotation: rotation as f32,
                radius: radius as f32,
                drop: (drop * radius) as f32,
            },
            Paint::Fill,
            color,
        );
    }

    /// An outlined rounded rectangle of `w` by `h` design units at `scale`: a ring when they
    /// are equal, a pill, or the long bar.
    #[allow(clippy::too_many_arguments)]
    fn line(
        &mut self,
        w: f64,
        h: f64,
        centre: (f64, f64),
        rotation: f64,
        color: [u8; 3],
        scale: f64,
    ) {
        if scale <= 0.0 {
            return;
        }
        let cluster = &self.animation.file.cluster;
        let width = w * self.unit * cluster.scale * scale;
        let height = h * self.unit * cluster.scale * scale;
        self.push(
            Shape::RoundRect {
                centre: [centre.0 as f32, centre.1 as f32],
                rotation: rotation as f32,
                width: width as f32,
                height: height as f32,
                radius: (width.min(height) / 2.0) as f32,
            },
            Paint::Stroke((cluster.line_width * self.unit * scale) as f32),
            color,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn kind(
        &mut self,
        kind: &str,
        w: f64,
        h: f64,
        centre: (f64, f64),
        rotation: f64,
        color: [u8; 3],
        scale: f64,
    ) {
        let s = self.animation.file.cluster.scale;
        match kind {
            "line" => self.line(w, h, centre, rotation, color, scale),
            "half" => self.half(
                w * self.unit * s * scale,
                HALF_DROP_CLUSTER,
                centre,
                rotation,
                color,
            ),
            _ => {
                let radii = self.animation.outline(kind).to_vec();
                self.outline(&radii, w * self.unit * s * scale, centre, rotation, color)
            }
        }
    }

    /// An actor of the cluster at `t`, gathered towards the centre by `k` (1 in place, 0 in
    /// the middle).
    fn actor(&mut self, actor: &Actor, t: f64, k: f64, (cx, cy): (f64, f64)) {
        let animation = self.animation;
        let q = animation.hop(&actor.keys, t);
        let (a, b) = (q.a, q.b);
        let (kx, ky, kr) = animation.knock(actor, t);
        let rotation = q.r + kr;
        let from = animation.color(&a.color, self.dark);
        let to = animation.color(&b.color, self.dark);
        let color =
            [0, 1, 2].map(|i| lerp(f64::from(from[i]), f64::from(to[i]), q.u).round() as u8);
        let s = animation.file.cluster.scale;
        let centre = (
            cx + (q.x + kx) * self.unit * s * k,
            cy + (q.y + ky) * self.unit * s * k,
        );
        if a.kind == b.kind && a.kind == "line" {
            self.line(
                lerp(a.w, b.w, q.u),
                lerp(a.h, b.h, q.u),
                centre,
                rotation,
                color,
                k,
            );
        } else if a.kind == b.kind {
            self.kind(
                &a.kind,
                lerp(a.w, b.w, q.u),
                0.0,
                centre,
                rotation,
                color,
                k,
            );
        } else if is_outline(&a.kind) && is_outline(&b.kind) {
            // Two filled outlines: morph point by point.
            let radii: Vec<f64> = animation
                .outline(&a.kind)
                .iter()
                .zip(animation.outline(&b.kind))
                .map(|(ra, rb)| lerp(*ra, *rb, q.u))
                .collect();
            self.outline(
                &radii,
                lerp(a.w, b.w, q.u) * self.unit * s * k,
                centre,
                rotation,
                color,
            );
        } else {
            // Different kinds: the old one shrinks away and the new one grows in, crossing at
            // the hop's middle.
            let s0 = 1.0 - io(clamp01(q.u * 2.0));
            let s1 = io(clamp01(q.u * 2.0 - 1.0));
            if s0 > 0.01 {
                self.kind(&a.kind, a.w, a.h, centre, rotation, from, s0 * k);
            }
            if s1 > 0.01 {
                self.kind(&b.kind, b.w, b.h, centre, rotation, to, s1 * k);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Checking the file
// ---------------------------------------------------------------------------------------

fn validate(file: &File) -> Result<(), String> {
    fn fail<T>(at: &str, why: impl std::fmt::Display) -> Result<T, String> {
        Err(format!("{at}: {why}"))
    }
    fn positive(value: f64, at: &str) -> Result<(), String> {
        if value > 0.0 && value.is_finite() {
            Ok(())
        } else {
            fail(at, "must be more than 0")
        }
    }
    if file.schema != 1 {
        return fail("schema", "must be 1");
    }
    positive(file.loop_length, "loop")?;
    if !(1..=240).contains(&file.frame_rate) {
        return fail("frame_rate", "must be 1 to 240");
    }
    positive(file.design_box, "design_box")?;
    if !(8..=4096).contains(&file.outline_points) {
        return fail("outline_points", "must be 8 to 4096");
    }
    let palette = &file.palette;
    for (theme, other, name) in [
        (&palette.light, &palette.dark, "palette.dark"),
        (&palette.dark, &palette.light, "palette.light"),
    ] {
        for colour in theme.keys() {
            if !other.contains_key(colour) {
                return fail(name, format!("has no colour `{colour}`"));
            }
        }
    }
    for (theme, name) in [(&palette.light, "light"), (&palette.dark, "dark")] {
        for (colour, text) in theme {
            if hex(text).is_none() {
                return fail(
                    &format!("palette.{name}"),
                    format!("colour `{colour}` must be \"#RRGGBB\""),
                );
            }
        }
    }
    if !palette.light.contains_key("background") {
        return fail("palette", "needs a `background` colour in each theme");
    }
    let color = |name: &str, at: &str| -> Result<(), String> {
        if palette.light.contains_key(name) {
            Ok(())
        } else {
            fail(at, format!("names no colour of the palette: `{name}`"))
        }
    };
    let cluster = &file.cluster;
    positive(cluster.scale, "cluster.scale")?;
    positive(cluster.beat, "cluster.beat")?;
    positive(cluster.hop, "cluster.hop")?;
    positive(cluster.beats, "cluster.beats")?;
    if cluster.line_width < 0.0 {
        return fail("cluster.line_width", "must not be less than 0");
    }
    if cluster.actors.is_empty() {
        return fail("cluster.actors", "needs at least one actor");
    }
    let mut names: Vec<&str> = Vec::new();
    for (i, actor) in cluster.actors.iter().enumerate() {
        let at = format!("cluster.actors[{i}]");
        if names.contains(&actor.name.as_str()) {
            return fail(&at, format!("the name `{}` is used twice", actor.name));
        }
        names.push(&actor.name);
        if actor.keys.len() < 2 {
            return fail(&at, "needs at least two keys");
        }
        if actor.keys[0].beat != 0.0 {
            return fail(&format!("{at}.keys[0].beat"), "must be 0");
        }
        for (j, key) in actor.keys.iter().enumerate() {
            let at = format!("{at}.keys[{j}]");
            if j > 0 && key.beat <= actor.keys[j - 1].beat {
                return fail(&format!("{at}.beat"), "must be later than the key before");
            }
            if key.beat > cluster.beats {
                return fail(&format!("{at}.beat"), "must not be after `cluster.beats`");
            }
            if !cluster.slots.contains_key(&key.slot) {
                return fail(
                    &format!("{at}.slot"),
                    format!("names no slot: `{}`", key.slot),
                );
            }
            if !known_kind(&key.kind) {
                return fail(
                    &format!("{at}.kind"),
                    format!("is no known kind: `{}`", key.kind),
                );
            }
            positive(key.w, &format!("{at}.w"))?;
            positive(key.h, &format!("{at}.h"))?;
            color(&key.color, &format!("{at}.color"))?;
        }
    }
    let knock = &file.knock;
    if !names.contains(&knock.by.as_str()) {
        return fail("knock.by", format!("names no actor: `{}`", knock.by));
    }
    positive(knock.step, "knock.step")?;
    positive(knock.rise, "knock.rise")?;
    positive(knock.lasts, "knock.lasts")?;
    let tl = &file.timeline;
    positive(tl.seed, "timeline.seed")?;
    for (later, earlier, at, why) in [
        (tl.field, tl.seed, "timeline.field", "must be after `seed`"),
        (tl.hero, tl.field, "timeline.hero", "must be after `field`"),
        (tl.clear, tl.hero, "timeline.clear", "must be after `hero`"),
        (tl.home, tl.clear, "timeline.home", "must be after `clear`"),
    ] {
        if later <= earlier {
            return fail(at, why);
        }
    }
    if cluster.beats * cluster.beat + tl.home >= file.loop_length {
        return fail(
            "loop",
            "must be longer than the cluster's beats and `timeline.home`",
        );
    }
    let seed = &file.seed;
    color(&seed.color, "seed.color")?;
    for (kind, at) in [
        (&seed.kind, "seed.kind"),
        (&seed.morph, "seed.morph"),
        (&seed.twin, "seed.twin"),
    ] {
        if !is_outline(kind) || !known_kind(kind) {
            return fail(at, format!("must be a filled outline kind: `{kind}`"));
        }
    }
    if !(seed.morph_end > 0.0 && seed.split_end > seed.morph_end && seed.split_end < 1.0) {
        return fail("seed", "needs 0 < `morph_end` < `split_end` < 1");
    }
    positive(seed.size, "seed.size")?;
    let field = &file.field;
    if field.items.is_empty() {
        return fail(
            "field.items",
            "needs at least one item (the first is where the seed goes)",
        );
    }
    positive(field.pop, "field.pop")?;
    positive(field.clear_duration, "field.clear_duration")?;
    positive(field.wobble_wrap, "field.wobble_wrap")?;
    if field.seed_back_from >= 1.0 {
        return fail("field.seed_back_from", "must be less than 1");
    }
    for (i, item) in field.items.iter().enumerate() {
        let at = format!("field.items[{i}]");
        if item.kind == "line" || !known_kind(&item.kind) {
            return fail(
                &format!("{at}.kind"),
                format!("must be a filled outline kind or `half`: `{}`", item.kind),
            );
        }
        color(&item.color, &format!("{at}.color"))?;
        positive(item.size, &format!("{at}.size"))?;
    }
    let hero = &file.hero;
    color(&hero.color, "hero.color")?;
    positive(hero.pop, "hero.pop")?;
    positive(hero.clear_duration, "hero.clear_duration")?;
    for (i, wave) in hero.waves.iter().enumerate() {
        if wave.wave != "cos" && wave.wave != "sin" {
            return fail(
                &format!("hero.waves[{i}].wave"),
                "must be \"cos\" or \"sin\"",
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------
// What the waiting window logs
// ---------------------------------------------------------------------------------------

/// What a waiting window measures of its frames, for the line it logs when it fades.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameStats {
    frames: u64,
    build: Duration,
    draw: Duration,
}

impl FrameStats {
    /// Counts one frame: `build` to make its commands, `draw` to put them on the screen.
    pub fn add(&mut self, build: Duration, draw: Duration) {
        self.frames += 1;
        self.build += build;
        self.draw += draw;
    }

    /// The frames drawn so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    fn average(&self, total: Duration) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            total.as_secs_f64() * 1000.0 / self.frames as f64
        }
    }

    /// The line logged when the waiting window starts, `size` pixels at `dpi`.
    pub fn shown_line(
        size: (u32, u32),
        dpi: u32,
        dark: bool,
        reduce_motion: bool,
        interval: Option<Duration>,
    ) -> String {
        let theme = if dark { "dark" } else { "light" };
        let motion = match (reduce_motion, interval) {
            (true, _) => "animations off, one still frame".to_string(),
            (false, Some(every)) => format!("a frame every {:.1} ms", every.as_secs_f64() * 1000.0),
            (false, None) => "no frames while hidden".to_string(),
        };
        format!(
            "boot animation: the waiting window shows at {}x{} px, {dpi} dpi, {theme} theme, {motion}",
            size.0, size.1
        )
    }

    /// The line logged when the waiting window fades, `shown` after it started.
    pub fn faded_line(&self, size: (u32, u32), dpi: u32, shown: Duration) -> String {
        format!(
            "boot animation: the waiting window faded after {:.2} s at {}x{} px, {dpi} dpi: {} frames drawn, {:.2} ms to build and {:.2} ms to draw a frame on average",
            shown.as_secs_f64(),
            size.0,
            size.1,
            self.frames,
            self.average(self.build),
            self.average(self.draw),
        )
    }
}

#[cfg(test)]
mod tests;
