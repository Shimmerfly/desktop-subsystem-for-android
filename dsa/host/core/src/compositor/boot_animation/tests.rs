use super::*;

fn animation() -> &'static BootAnimation {
    embedded().expect("the embedded boot animation reads")
}

/// The embedded file with `from` replaced by `to`, read.
fn edited(from: &str, to: &str) -> Result<BootAnimation, String> {
    assert!(SOURCE.contains(from), "the file has no `{from}` to edit");
    BootAnimation::parse(&SOURCE.replacen(from, to, 1))
}

#[test]
fn fr7_boot_animation_json_parses_and_every_key_is_valid() {
    let animation = animation();
    assert_eq!(animation.loop_length(), Duration::from_secs(11));
    assert_eq!(animation.background(false), [0xFF, 0xFF, 0xFF]);
    assert_eq!(animation.background(true), [0x20, 0x21, 0x24]);
    // Each broken file is refused, saying where.
    let refused = |from: &str, to: &str, says: &str| {
        let why = edited(from, to).expect_err(&format!("`{to}` is refused"));
        assert!(why.contains(says), "`{to}` gives \"{why}\", not \"{says}\"");
    };
    refused(
        "\"schema\": 1,",
        "\"schema\": 1, \"bogus\": 2,",
        "unknown field `bogus`",
    );
    refused("\"rise\": 9,", "", "missing field `rise`");
    refused(
        "\"slot\": \"TT\"",
        "\"slot\": \"XX\"",
        "names no slot: `XX`",
    );
    refused(
        "\"kind\": \"leaf\"",
        "\"kind\": \"blob7\"",
        "must be a filled outline kind or `half`",
    );
    refused(
        "\"kind\": \"rsquare\", \"w\": 8",
        "\"kind\": \"zigzag\", \"w\": 8",
        "is no known kind: `zigzag`",
    );
    refused(
        "\"color\": \"pink\"",
        "\"color\": \"teal\"",
        "names no colour of the palette: `teal`",
    );
    refused(
        "\"ink\": \"#E8EAED\",",
        "",
        "palette.dark: has no colour `ink`",
    );
    refused(
        "\"ink\": \"#2B2F36\"",
        "\"ink\": \"2B2F36\"",
        "must be \"#RRGGBB\"",
    );
    refused(
        "\"beat\": 4.6,",
        "\"beat\": 3.9,",
        "must be later than the key before",
    );
    refused(
        "\"by\": \"ring\"",
        "\"by\": \"nobody\"",
        "knock.by: names no actor",
    );
    refused("\"home\": 6.4", "\"home\": 7.5", "loop: must be longer");
    refused(
        "\"wave\": \"cos\"",
        "\"wave\": \"tan\"",
        "must be \"cos\" or \"sin\"",
    );
    refused(
        "\"frame_rate\": 60",
        "\"frame_rate\": 0",
        "frame_rate: must be 1 to 240",
    );
    refused(
        "\"morph\": \"clover\"",
        "\"morph\": \"line\"",
        "seed.morph: must be a filled outline kind",
    );
    // Every kind the file names is drawn as what it is.
    for t in [0.0, 1.1, 2.15, 3.1, 4.3, 5.0, 7.0, 9.5, 10.6] {
        let frame = animation.frame(t, (400, 320), 96, false);
        assert!(!frame.commands.is_empty(), "something is drawn at {t} s");
    }
}

#[test]
fn fr7_boot_animation_frames_are_deterministic() {
    let animation = animation();
    let again = BootAnimation::parse(SOURCE).expect("reads again");
    for t in [0.0, 0.73, 2.2, 3.18, 4.6, 5.3, 6.9, 8.8, 10.5] {
        for dark in [false, true] {
            let frame = animation.frame(t, (400, 320), 96, dark);
            assert_eq!(frame, animation.frame(t, (400, 320), 96, dark));
            assert_eq!(frame, again.frame(t, (400, 320), 96, dark));
        }
    }
    // The dark theme draws the black outline light and changes no other colour.
    let light = animation.frame(0.0, (400, 320), 96, false);
    let dark = animation.frame(0.0, (400, 320), 96, true);
    assert_eq!(light.commands.len(), dark.commands.len());
    for (l, d) in light.commands.iter().zip(&dark.commands) {
        assert_eq!(l.shape, d.shape);
        if matches!(l.paint, Paint::Stroke(_)) && l.color == [0x2B, 0x2F, 0x36] {
            assert_eq!(d.color, [0xE8, 0xEA, 0xED]);
        } else {
            assert_eq!(l.color, d.color);
        }
    }
}

fn points_of(frame: &Frame) -> Vec<[f32; 2]> {
    frame
        .commands
        .iter()
        .flat_map(|c| match &c.shape {
            Shape::Polygon(points) => points.clone(),
            Shape::RoundRect {
                centre,
                width,
                height,
                ..
            } => vec![*centre, [*width, *height]],
            Shape::HalfDisc { centre, radius, .. } => vec![*centre, [*radius, 0.0]],
        })
        .collect()
}

#[test]
fn fr7_boot_animation_loop_is_seamless() {
    let animation = animation();
    let length = animation.loop_length();
    // 11.0 s is frame 0 again.
    assert_eq!(animation.time_at(length, false), 0.0);
    assert_eq!(
        animation.frame(animation.time_at(length, false), (400, 320), 96, false),
        animation.frame(0.0, (400, 320), 96, false)
    );
    // And the moment before it is the same picture to well under a pixel.
    let first = animation.frame(0.0, (400, 320), 96, false);
    let last = animation.frame(length.as_secs_f64() - 1e-6, (400, 320), 96, false);
    assert_eq!(first.commands.len(), last.commands.len());
    for (a, b) in points_of(&first).iter().zip(points_of(&last)) {
        assert!((a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01);
    }
    for (a, b) in first.commands.iter().zip(&last.commands) {
        assert_eq!(a.color, b.color);
    }
}

#[test]
fn fr7_boot_animation_semicircle_is_exact() {
    let animation = animation();
    // At 3.1 s the blue actor is Android's semicircle, still, at the top slot.
    let frame = animation.frame(3.1, (400, 320), 96, false);
    let unit = 320.0 / 400.0;
    let Shape::HalfDisc {
        centre,
        rotation,
        radius,
        drop,
    } = frame.commands[0].shape
    else {
        panic!("the blue actor is a semicircle: {:?}", frame.commands[0]);
    };
    assert!((radius - 10.0 * unit * 1.35).abs() < 1e-4);
    assert!((drop - 0.21 * radius).abs() < 1e-4);
    assert!((centre[0] - 200.0).abs() < 1e-4 && (centre[1] - 112.48).abs() < 1e-3);
    assert_eq!(rotation, 0.0);
    // Drawn, it is a half disc: full inside, empty outside, its flat side straight.
    let pixels = raster::draw(&frame);
    let at = |x: f32, y: f32| {
        let i = ((y as usize) * 400 + x as usize) * 4;
        [pixels[i], pixels[i + 1], pixels[i + 2]]
    };
    let (cx, cy) = (centre[0], centre[1] + drop);
    let blue = [232, 107, 61];
    let white = [255, 255, 255];
    // Just inside the dome and the flat side, and just outside both.
    assert_eq!(at(cx, cy - radius + 1.5), blue);
    assert_eq!(at(cx, cy - 1.5), blue);
    assert_eq!(at(cx, cy - radius - 1.5), white);
    assert_eq!(at(cx, cy + 1.5), white);
    let diagonal = radius / std::f32::consts::SQRT_2;
    assert_eq!(at(cx + diagonal - 1.5, cy - diagonal + 1.5), blue);
    assert_eq!(at(cx + diagonal + 1.5, cy - diagonal - 1.5), white);
}

#[test]
fn fr7_boot_animation_bar_sweep_knocks_an_actor() {
    let animation = animation();
    // The bar is the one that knocks; it is never knocked.
    assert!(animation.knocks("ring").is_empty());
    // The long bar sweeps through the middle from 2.0 to 2.3 s and up from 3.0 to 3.3 s:
    // the actors it crosses are flung hard.
    let swept: Vec<(&str, Knock)> = ["blue", "green", "orange", "dot"]
        .into_iter()
        .flat_map(|name| animation.knocks(name).iter().map(move |k| (name, *k)))
        .collect();
    assert!(swept.len() >= 4, "{swept:?}");
    for (name, knock) in &swept {
        let sweeping = (2.0..2.35).contains(&knock.at) || (3.0..3.35).contains(&knock.at);
        assert!(sweeping, "{name} is knocked at {} s", knock.at);
        assert!((knock.push.0.hypot(knock.push.1) - 22.0).abs() < 1e-9);
        assert_eq!(knock.spin.abs(), 1.6);
    }
    // The orange actor is pushed off its keyed place a moment after its knock, then springs
    // back to where it would be with no knock at all.
    let orange = animation.knocks("orange")[0];
    let unknocked =
        BootAnimation::parse(&SOURCE.replacen("\"rise\": 9", "\"rise\": 900", 1)).expect("reads");
    let place = |animation: &BootAnimation, t: f64| {
        centre_of(&animation.frame(t, (400, 400), 96, false).commands[3].shape)
    };
    let pushed = place(animation, orange.at + 0.11);
    let calm = place(animation, orange.at - 0.001);
    assert!((pushed[0] - calm[0]).abs() > 10.0, "{pushed:?} {calm:?}");
    let settled = place(animation, orange.at + 1.5);
    let keyed = place(&unknocked, orange.at + 1.5);
    assert!((settled[0] - keyed[0]).abs() < 0.5 && (settled[1] - keyed[1]).abs() < 0.5);
}

/// Where a shape is: the centre it is turned about, or the middle of its points.
fn centre_of(shape: &Shape) -> [f32; 2] {
    match shape {
        Shape::Polygon(points) => {
            let n = points.len() as f32;
            let sum = points
                .iter()
                .fold([0.0, 0.0], |s, p| [s[0] + p[0], s[1] + p[1]]);
            [sum[0] / n, sum[1] / n]
        }
        Shape::RoundRect { centre, .. } | Shape::HalfDisc { centre, .. } => *centre,
    }
}

enum Expect {
    Polygon {
        first: [f64; 2],
        points: usize,
    },
    RoundRect {
        centre: [f64; 2],
        rotation: f64,
        size: [f64; 2],
        stroke: f64,
    },
    HalfDisc {
        centre: [f64; 2],
        rotation: f64,
        radius: f64,
        drop: f64,
    },
}

#[test]
fn fr7_boot_animation_matches_the_preview() {
    // Written down from the preview's engine (tools/boot-animation-preview/engine.js) for a
    // 400 by 320 window at 96 dpi in the light theme: at each time, the number of commands,
    // and the first, middle and last command.
    let expected = [
        (
            0.00,
            5,
            0,
            Expect::Polygon {
                first: [209.7200, 112.4800],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            0.00,
            5,
            2,
            Expect::Polygon {
                first: [165.4400, 190.2400],
                points: 120,
            },
            [46, 158, 98],
        ),
        (
            0.00,
            5,
            4,
            Expect::Polygon {
                first: [200.7621, 204.2302],
                points: 120,
            },
            [245, 184, 46],
        ),
        (
            1.10,
            5,
            0,
            Expect::Polygon {
                first: [206.6990, 114.1905],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            1.10,
            5,
            2,
            Expect::RoundRect {
                centre: [241.0400, 188.0800],
                rotation: 0.0000,
                size: [11.8800, 11.8800],
                stroke: 2.0800,
            },
            [46, 158, 98],
        ),
        (
            1.10,
            5,
            4,
            Expect::Polygon {
                first: [206.1261, 169.8206],
                points: 120,
            },
            [245, 184, 46],
        ),
        (
            2.15,
            5,
            0,
            Expect::Polygon {
                first: [207.0200, 101.6800],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            2.15,
            5,
            2,
            Expect::Polygon {
                first: [162.1707, 197.0079],
                points: 120,
            },
            [46, 158, 98],
        ),
        (
            2.15,
            5,
            4,
            Expect::Polygon {
                first: [196.0468, 208.3725],
                points: 120,
            },
            [245, 184, 46],
        ),
        (
            3.10,
            5,
            0,
            Expect::HalfDisc {
                centre: [200.0000, 112.4800],
                rotation: 0.0000,
                radius: 10.8000,
                drop: 2.2680,
            },
            [61, 107, 232],
        ),
        (
            3.10,
            5,
            2,
            Expect::RoundRect {
                centre: [240.9950, 188.1866],
                rotation: -0.0078,
                size: [11.8800, 11.8800],
                stroke: 2.0800,
            },
            [46, 158, 98],
        ),
        (
            3.10,
            5,
            4,
            Expect::Polygon {
                first: [198.7676, 170.7120],
                points: 120,
            },
            [245, 184, 46],
        ),
        (
            4.30,
            6,
            0,
            Expect::Polygon {
                first: [196.3250, 142.1128],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            4.30,
            6,
            3,
            Expect::Polygon {
                first: [212.3742, 170.5484],
                points: 120,
            },
            [239, 106, 58],
        ),
        (
            4.30,
            6,
            5,
            Expect::Polygon {
                first: [210.2118, 160.0000],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            5.00,
            2,
            0,
            Expect::Polygon {
                first: [199.9953, 168.9788],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            5.00,
            2,
            1,
            Expect::Polygon {
                first: [212.6182, 163.0299],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            7.00,
            30,
            0,
            Expect::Polygon {
                first: [119.9815, 102.0953],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            7.00,
            30,
            15,
            Expect::Polygon {
                first: [178.5498, 200.5017],
                points: 120,
            },
            [207, 206, 224],
        ),
        (
            7.00,
            30,
            29,
            Expect::Polygon {
                first: [198.3723, 295.9178],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            9.50,
            31,
            0,
            Expect::Polygon {
                first: [119.9975, 102.3149],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            9.50,
            31,
            15,
            Expect::Polygon {
                first: [178.9010, 196.2829],
                points: 120,
            },
            [207, 206, 224],
        ),
        (
            9.50,
            31,
            30,
            Expect::Polygon {
                first: [206.0437, 204.3587],
                points: 240,
            },
            [61, 107, 232],
        ),
        (
            10.60,
            6,
            0,
            Expect::Polygon {
                first: [208.8560, 116.7040],
                points: 120,
            },
            [61, 107, 232],
        ),
        (
            10.60,
            6,
            3,
            Expect::Polygon {
                first: [244.7720, 185.5840],
                points: 120,
            },
            [239, 106, 58],
        ),
        (
            10.60,
            6,
            5,
            Expect::Polygon {
                first: [205.2685, 160.0000],
                points: 120,
            },
            [61, 107, 232],
        ),
    ];
    let animation = animation();
    let near = |a: f32, b: f64| (f64::from(a) - b).abs() < 2e-3;
    for (t, count, index, expect, color) in expected {
        let frame = animation.frame(t, (400, 320), 96, false);
        assert_eq!(frame.commands.len(), count, "commands at {t} s");
        let command = &frame.commands[index];
        assert_eq!(command.color, color, "colour of #{index} at {t} s");
        let fine = match (&command.shape, &expect) {
            (Shape::Polygon(points), Expect::Polygon { first, points: n }) => {
                points.len() == *n && near(points[0][0], first[0]) && near(points[0][1], first[1])
            }
            (
                Shape::RoundRect {
                    centre,
                    rotation,
                    width,
                    height,
                    ..
                },
                Expect::RoundRect {
                    centre: c,
                    rotation: r,
                    size,
                    stroke,
                },
            ) => {
                near(centre[0], c[0])
                    && near(centre[1], c[1])
                    && near(*rotation, *r)
                    && near(*width, size[0])
                    && near(*height, size[1])
                    && matches!(command.paint, Paint::Stroke(w) if near(w, *stroke))
            }
            (
                Shape::HalfDisc {
                    centre,
                    rotation,
                    radius,
                    drop,
                },
                Expect::HalfDisc {
                    centre: c,
                    rotation: r,
                    radius: rr,
                    drop: d,
                },
            ) => {
                near(centre[0], c[0])
                    && near(centre[1], c[1])
                    && near(*rotation, *r)
                    && near(*radius, *rr)
                    && near(*drop, *d)
            }
            _ => false,
        };
        assert!(fine, "#{index} at {t} s is {command:?}");
    }
}

#[test]
fn fr7_boot_animation_is_drawn_at_the_windows_dpi() {
    let animation = animation();
    // The same window at 200 % is the same picture in twice the pixels, with outlines split
    // finer so they stay smooth.
    let small = animation.frame(9.5, (400, 320), 96, false);
    let large = animation.frame(9.5, (800, 640), 192, false);
    assert_eq!(small.commands.len(), large.commands.len());
    let hero = |frame: &Frame| match &frame.commands.last().expect("the hero").shape {
        Shape::Polygon(points) => points.clone(),
        other => panic!("{other:?}"),
    };
    let (a, b) = (hero(&small), hero(&large));
    assert!(b.len() > a.len());
    assert!((b[0][0] - 2.0 * a[0][0]).abs() < 1e-2 && (b[0][1] - 2.0 * a[0][1]).abs() < 1e-2);
    for frame in [&small, &large] {
        for command in &frame.commands {
            if let Shape::Polygon(points) = &command.shape {
                for (i, p) in points.iter().enumerate() {
                    let q = points[(i + 1) % points.len()];
                    let edge = (p[0] - q[0]).hypot(p[1] - q[1]);
                    // Outlines split into as many pieces as they may still be smooth.
                    assert!(edge < 4.0 * MAX_EDGE as f32, "an edge of {edge} px");
                }
            }
        }
    }
    assert_eq!(small.dpi, 96);
    assert_eq!(large.dpi, 192);
}

#[test]
fn fr7_boot_animation_reduce_motion_shows_the_first_frame_and_runs_no_timer() {
    let animation = animation();
    for elapsed in [0, 400, 2_150, 7_000, 60_000] {
        assert_eq!(animation.time_at(Duration::from_millis(elapsed), true), 0.0);
    }
    assert_eq!(animation.frame_interval(true, true), None);
    assert_eq!(animation.frame_interval(true, false), None);
    assert_eq!(
        animation.frame(
            animation.time_at(Duration::from_secs(5), true),
            (400, 320),
            96,
            false
        ),
        animation.frame(0.0, (400, 320), 96, false)
    );
}

#[test]
fn fr7_boot_animation_hidden_window_draws_nothing() {
    let animation = animation();
    assert_eq!(animation.frame_interval(false, false), None);
    let every = animation
        .frame_interval(false, true)
        .expect("a timer while seen");
    assert!((every.as_secs_f64() - 1.0 / 60.0).abs() < 1e-9);
}

#[test]
fn fr7_boot_animation_rasterizes_its_background_and_shapes() {
    let animation = animation();
    // An empty frame is its background, opaque.
    let mut frame = animation.frame(0.0, (32, 16), 96, true);
    frame.commands.clear();
    assert!(raster::draw(&frame)
        .chunks(4)
        .all(|p| p == [0x24, 0x21, 0x20, 0xFF]));
    // A ring covers its band and leaves its middle empty; the edges are antialiased.
    let ring = Frame {
        size: (40, 40),
        dpi: 96,
        background: [0, 0, 0],
        commands: vec![Command {
            shape: Shape::RoundRect {
                centre: [20.0, 20.0],
                rotation: 0.3,
                width: 24.0,
                height: 24.0,
                radius: 12.0,
            },
            paint: Paint::Stroke(4.0),
            color: [255, 255, 255],
            opacity: 1.0,
        }],
    };
    let pixels = raster::draw(&ring);
    let at = |x: usize, y: usize| pixels[(y * 40 + x) * 4];
    assert_eq!(at(20, 20), 0);
    assert_eq!(at(20, 8), 255);
    assert_eq!(at(32, 20), 255);
    assert_eq!(at(20, 3), 0);
    let total: f64 = pixels.chunks(4).map(|p| f64::from(p[0]) / 255.0).sum();
    // The band between radii 10 and 14: pi (14^2 - 10^2).
    let band = std::f64::consts::PI * (14.0 * 14.0 - 10.0 * 10.0);
    assert!((total - band).abs() < 3.0, "{total} against {band}");
    assert!(pixels.chunks(4).any(|p| p[0] > 0 && p[0] < 255));
    // A shape partly off the view is cut at its edge.
    let off = Frame {
        size: (10, 10),
        dpi: 96,
        background: [0, 0, 0],
        commands: vec![Command {
            shape: Shape::Polygon(vec![[-5.0, -5.0], [5.0, -5.0], [5.0, 15.0], [-5.0, 15.0]]),
            paint: Paint::Fill,
            color: [0, 0, 255],
            opacity: 1.0,
        }],
    };
    let pixels = raster::draw(&off);
    for y in 0..10 {
        for x in 0..10 {
            let blue = pixels[(y * 10 + x) * 4];
            assert_eq!(blue, if x < 5 { 255 } else { 0 }, "at {x}, {y}");
        }
    }
}

#[test]
fn fr7_boot_animation_logs_its_size_dpi_frames_and_timing() {
    let shown = FrameStats::shown_line(
        (500, 400),
        120,
        false,
        false,
        Some(Duration::from_micros(16_667)),
    );
    assert_eq!(
        shown,
        "boot animation: the waiting window shows at 500x400 px, 120 dpi, light theme, a frame every 16.7 ms"
    );
    let still = FrameStats::shown_line((800, 640), 192, true, true, None);
    assert!(still.ends_with("192 dpi, dark theme, animations off, one still frame"));
    let mut stats = FrameStats::default();
    stats.add(Duration::from_micros(200), Duration::from_micros(800));
    stats.add(Duration::from_micros(400), Duration::from_micros(1200));
    assert_eq!(stats.frames(), 2);
    assert_eq!(
        stats.faded_line((500, 400), 120, Duration::from_millis(8_420)),
        "boot animation: the waiting window faded after 8.42 s at 500x400 px, 120 dpi: 2 frames drawn, 0.30 ms to build and 1.00 ms to draw a frame on average"
    );
}
