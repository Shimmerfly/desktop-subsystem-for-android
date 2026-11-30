// The boot animation's rules, the same as the host core's `compositor::boot_animation`:
// it reads `boot-animation.json`, checks every key, and turns (time, view size, DPI, theme)
// into the frame's drawing commands in device pixels. The core and this file must agree to
// the last rule; when one changes, the other changes in the same commit.
//
// Loaded by index.html in a browser, and by Node (`require`) to check numbers.
(function (root) {
  "use strict";

  const TAU = Math.PI * 2;
  // The longest edge a filled outline gets, in device pixels: a larger outline is given more
  // points between its radii, so it stays smooth at any DPI.
  const MAX_EDGE = 1.5;
  // At most this many points between two radii.
  const MAX_SPLIT = 8;
  // Where the flat side of a semicircle lies below the actor's centre, as a share of its
  // radius: in the cluster (Android's mark) and in the field (the outline kind's geometry).
  const HALF_DROP_CLUSTER = 0.21;
  const HALF_DROP_FIELD = 0.42;

  const clamp = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x));
  const lerp = (a, b, t) => a + (b - a) * t;
  const io = t => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);
  const back = (t, k) => 1 + (k + 1) * Math.pow(t - 1, 3) + k * Math.pow(t - 1, 2);
  const in3 = t => t * t * t;

  // ---------- Outline kinds: N radii by angle, so any two morph point by point ----------
  function outlineKinds(N) {
    const polar = f => Array.from({ length: N }, (_, i) => f((i / N) * TAU));
    function fromPts(pts) {
      const r = new Array(N).fill(0);
      for (const [x, y] of pts) {
        const a = (Math.atan2(y, x) + TAU) % TAU;
        const i = Math.round((a / TAU) * N) % N;
        r[i] = Math.max(r[i], Math.hypot(x, y));
      }
      for (let k = 0; k < 4; k++)
        for (let i = 0; i < N; i++) if (!r[i]) r[i] = (r[(i + N - 1) % N] + r[(i + 1) % N]) / 2;
      return r;
    }
    const seg = (f, n = 80) => Array.from({ length: n + 1 }, (_, i) => f(i / n));
    function roundRectPts(w, h, rad) {
      const pts = [], x = w / 2 - rad, y = h / 2 - rad;
      for (const [cx, cy, a0] of [[x, -y, -Math.PI / 2], [x, y, 0], [-x, y, Math.PI / 2], [-x, -y, Math.PI]])
        pts.push(...seg(u => [cx + rad * Math.cos(a0 + (u * Math.PI) / 2), cy + rad * Math.sin(a0 + (u * Math.PI) / 2)], 30));
      for (let i = 0; i < 4; i++) {
        const a = pts[i * 31 + 30], b = pts[((i + 1) % 4) * 31];
        pts.push(...seg(u => [lerp(a[0], b[0], u), lerp(a[1], b[1], u)], 40));
      }
      return pts;
    }
    const kinds = {
      circle: () => polar(() => 1),
      scallop: () => polar(a => 0.9 + 0.1 * Math.cos(9 * a)),
      flower: () => polar(a => 0.82 + 0.18 * Math.cos(8 * a)),
      cloud: () => polar(a => 0.86 + 0.14 * Math.cos(6 * a)),
      clover: () => polar(a => 0.6 + 0.4 * Math.pow(Math.abs(Math.cos(2 * a)), 0.8)),
      bean: () => polar(a => 0.7 + 0.3 * Math.abs(Math.cos(a))),
      rsquare: () => fromPts(roundRectPts(1.6, 1.6, 0.42)),
      tri: () => fromPts([0, 1, 2].flatMap(k => {
        const a0 = -Math.PI / 2 + k * 2.0944, a1 = a0 + 2.0944;
        return seg(u => {
          const s = 0.8 + 0.2 * Math.sin(u * Math.PI);
          return [lerp(Math.cos(a0), Math.cos(a1), u) * s, lerp(Math.sin(a0), Math.sin(a1), u) * s + 0.1];
        });
      })),
      fan: () => fromPts([
        ...seg(u => [-0.62 + 1.5 * Math.cos((u * Math.PI) / 2), -0.62 + 1.5 * Math.sin((u * Math.PI) / 2)]),
        ...seg(u => [-0.62, lerp(0.88, -0.62, u)]),
        ...seg(u => [lerp(-0.62, 0.88, u), -0.62]),
      ]),
      leaf: () => polar(a => { const c = Math.cos(a - 0.5); return 0.62 + 0.38 * c * c; }),
    };
    return name => {
      const m = /^pill(\d+(\.\d+)?)$/.exec(name);
      if (m) { const k = +m[1]; return k >= 1 ? fromPts(roundRectPts(2, 2 / k, 1 / k)) : null; }
      return kinds[name] ? kinds[name]() : null;
    };
  }
  const isOutline = name => name !== "line" && name !== "half";
  const knownKind = name => name === "line" || name === "half" || outlineKinds(8)(name) !== null;

  // ---------- Reading and checking the file ----------
  const SHAPE = {
    schema: "int", loop: "num", frame_rate: "int", design_box: "num", outline_points: "int",
    palette: { light: "colors", dark: "colors" },
    cluster: {
      scale: "num", line_width: "num", beat: "num", hop: "num", beats: "num", slots: "slots",
      actors: [{ name: "str", keys: [{ beat: "num", slot: "str", kind: "str", w: "num", h: "num", turn: "num", color: "str" }] }],
    },
    knock: { by: "str", step: "num", reach: "num", long_bar: "num", power: "num", long_power: "num", spin: "num",
      long_spin: "num", min_cross: "num", cross: "num", rise: "num", lasts: "num" },
    timeline: { seed: "num", field: "num", hero: "num", clear: "num", home: "num" },
    seed: { color: "str", kind: "str", morph: "str", twin: "str", size: "num", breath: "num", turn: "num", morph_end: "num",
      split_end: "num", main_offset: "pair", main_shrink: "num", twin_offset: "pair", twin_size: "num" },
    field: { pop: "num", overshoot: "num", first_delay: "num", spread: "num", wave_y_weight: "num", travel_from: "num",
      settle_turn: "num", bob_speed: "num", bob: "num", sway_speed: "num", sway: "num", wobble_step: "num",
      wobble_wrap: "num", clear_stagger: "num", clear_duration: "num", seed_back_from: "num",
      items: [{ kind: "str", color: "str", x: "num", y: "num", size: "num", turn: "num" }] },
    hero: { color: "str", pop: "num", overshoot: "num", clear_from: "num", clear_duration: "num", size: "num", y: "num",
      spin: "num", waves: [{ amplitude: "num", lobes: "num", speed: "num", wave: "str" }] },
    home: { overshoot: "num", seed_fade: "num" },
  };

  function shapeCheck(value, shape, at) {
    const fail = why => { throw new Error(`${at || "the file"}: ${why}`); };
    const isNum = v => typeof v === "number" && Number.isFinite(v);
    if (shape === "num") { if (!isNum(value)) fail("must be a number"); return; }
    if (shape === "int") { if (!Number.isInteger(value) || value < 0) fail("must be a whole number"); return; }
    if (shape === "str") { if (typeof value !== "string") fail("must be a string"); return; }
    if (shape === "pair") { if (!Array.isArray(value) || value.length !== 2 || !value.every(isNum)) fail("must be [x, y]"); return; }
    if (shape === "slots") {
      if (!value || typeof value !== "object" || Array.isArray(value)) fail("must be an object of [x, y]");
      for (const [k, v] of Object.entries(value)) shapeCheck(v, "pair", `${at}.${k}`);
      return;
    }
    if (shape === "colors") {
      if (!value || typeof value !== "object" || Array.isArray(value)) fail("must be an object of colours");
      for (const [k, v] of Object.entries(value))
        if (typeof v !== "string" || !/^#[0-9A-Fa-f]{6}$/.test(v)) fail(`colour \`${k}\` must be "#RRGGBB"`);
      return;
    }
    if (Array.isArray(shape)) {
      if (!Array.isArray(value)) fail("must be a list");
      value.forEach((v, i) => shapeCheck(v, shape[0], `${at}[${i}]`));
      return;
    }
    if (!value || typeof value !== "object" || Array.isArray(value)) fail("must be an object");
    for (const k of Object.keys(value)) if (!(k in shape)) fail(`unknown key \`${k}\``);
    for (const k of Object.keys(shape)) {
      if (!(k in value)) fail(`missing key \`${k}\``);
      shapeCheck(value[k], shape[k], at ? `${at}.${k}` : k);
    }
  }

  function validate(d) {
    const fail = (at, why) => { throw new Error(`${at}: ${why}`); };
    const positive = (v, at) => { if (!(v > 0)) fail(at, "must be more than 0"); };
    if (d.schema !== 1) fail("schema", "must be 1");
    positive(d.loop, "loop");
    if (d.frame_rate < 1 || d.frame_rate > 240) fail("frame_rate", "must be 1 to 240");
    positive(d.design_box, "design_box");
    if (d.outline_points < 8 || d.outline_points > 4096) fail("outline_points", "must be 8 to 4096");
    const light = Object.keys(d.palette.light).sort(), dark = Object.keys(d.palette.dark).sort();
    for (const n of light) if (!dark.includes(n)) fail("palette.dark", `has no colour \`${n}\``);
    for (const n of dark) if (!light.includes(n)) fail("palette.light", `has no colour \`${n}\``);
    if (!light.includes("background")) fail("palette", "needs a `background` colour in each theme");
    const color = (c, at) => { if (!(c in d.palette.light)) fail(at, `names no colour of the palette: \`${c}\``); };
    const c = d.cluster;
    positive(c.scale, "cluster.scale"); positive(c.beat, "cluster.beat"); positive(c.hop, "cluster.hop"); positive(c.beats, "cluster.beats");
    if (c.line_width < 0) fail("cluster.line_width", "must not be less than 0");
    if (!c.actors.length) fail("cluster.actors", "needs at least one actor");
    const names = new Set();
    c.actors.forEach((a, i) => {
      const at = `cluster.actors[${i}]`;
      if (names.has(a.name)) fail(at, `the name \`${a.name}\` is used twice`);
      names.add(a.name);
      if (a.keys.length < 2) fail(at, "needs at least two keys");
      if (a.keys[0].beat !== 0) fail(`${at}.keys[0].beat`, "must be 0");
      a.keys.forEach((k, j) => {
        const kat = `${at}.keys[${j}]`;
        if (j > 0 && !(k.beat > a.keys[j - 1].beat)) fail(`${kat}.beat`, "must be later than the key before");
        if (k.beat > c.beats) fail(`${kat}.beat`, "must not be after `cluster.beats`");
        if (!(k.slot in c.slots)) fail(`${kat}.slot`, `names no slot: \`${k.slot}\``);
        if (!knownKind(k.kind)) fail(`${kat}.kind`, `is no known kind: \`${k.kind}\``);
        positive(k.w, `${kat}.w`); positive(k.h, `${kat}.h`);
        color(k.color, `${kat}.color`);
      });
    });
    const k = d.knock;
    if (!names.has(k.by)) fail("knock.by", `names no actor: \`${k.by}\``);
    positive(k.step, "knock.step"); positive(k.rise, "knock.rise"); positive(k.lasts, "knock.lasts");
    const t = d.timeline;
    positive(t.seed, "timeline.seed");
    if (!(t.field > t.seed)) fail("timeline.field", "must be after `seed`");
    if (!(t.hero > t.field)) fail("timeline.hero", "must be after `field`");
    if (!(t.clear > t.hero)) fail("timeline.clear", "must be after `hero`");
    if (!(t.home > t.clear)) fail("timeline.home", "must be after `clear`");
    if (!(c.beats * c.beat + t.home < d.loop)) fail("loop", "must be longer than the cluster's beats and `timeline.home`");
    const s = d.seed;
    color(s.color, "seed.color");
    for (const n of ["kind", "morph", "twin"]) if (!isOutline(s[n]) || !knownKind(s[n])) fail(`seed.${n}`, `must be a filled outline kind: \`${s[n]}\``);
    if (!(s.morph_end > 0 && s.split_end > s.morph_end && s.split_end < 1)) fail("seed", "needs 0 < `morph_end` < `split_end` < 1");
    positive(s.size, "seed.size");
    const f = d.field;
    if (!f.items.length) fail("field.items", "needs at least one item (the first is where the seed goes)");
    positive(f.pop, "field.pop"); positive(f.clear_duration, "field.clear_duration"); positive(f.wobble_wrap, "field.wobble_wrap");
    if (!(f.seed_back_from < 1)) fail("field.seed_back_from", "must be less than 1");
    f.items.forEach((it, i) => {
      const at = `field.items[${i}]`;
      if (it.kind === "line" || !knownKind(it.kind)) fail(`${at}.kind`, `must be a filled outline kind or \`half\`: \`${it.kind}\``);
      color(it.color, `${at}.color`);
      positive(it.size, `${at}.size`);
    });
    const h = d.hero;
    color(h.color, "hero.color");
    positive(h.pop, "hero.pop"); positive(h.clear_duration, "hero.clear_duration");
    h.waves.forEach((w, i) => { if (w.wave !== "cos" && w.wave !== "sin") fail(`hero.waves[${i}].wave`, 'must be "cos" or "sin"'); });
  }

  // Reads the file's text into the animation, or throws an Error saying what is wrong and where.
  function parse(text) {
    let d;
    try { d = JSON.parse(text); } catch (e) { throw new Error(`not JSON: ${e.message}`); }
    shapeCheck(d, SHAPE, "");
    validate(d);
    const N = d.outline_points;
    const kindOf = outlineKinds(N);
    const outlines = new Map();
    const outline = name => { if (!outlines.has(name)) outlines.set(name, kindOf(name)); return outlines.get(name); };
    const c = d.cluster;
    const actors = c.actors.map(a => ({
      name: a.name,
      keys: a.keys.map(k => ({ t: k.beat * c.beat, x: c.slots[k.slot][0], y: c.slots[k.slot][1], k: k.kind, w: k.w, h: k.h, r: k.turn, c: k.color })),
    }));
    const anim = { d, N, outline, actors, end: c.beats * c.beat };
    anim.knocks = findKnocks(anim);
    const f = d.field, first = f.items[0];
    anim.field = f.items.map((it, i) => ({ ...it, dist: Math.hypot(it.x - first.x, (it.y - first.y) * f.wave_y_weight), wob: (i * f.wobble_step) % f.wobble_wrap }));
    anim.maxDist = Math.max(...anim.field.map(it => it.dist));
    return anim;
  }

  // ---------- Act 1: the cluster ----------
  function key(anim, keys, t) {
    let i = keys.length - 2;
    for (let j = 0; j < keys.length - 1; j++) if (t < keys[j + 1].t) { i = j; break; }
    const a = keys[i], b = keys[i + 1], dur = Math.min(anim.d.cluster.hop, b.t - a.t);
    const u = io(clamp((t - (b.t - dur)) / dur));
    return { a, b, u, x: lerp(a.x, b.x, u), y: lerp(a.y, b.y, u), r: lerp(a.r, b.r, u) };
  }

  // Wherever the outline actor touches another, that one is knocked away and springs back.
  // The contacts are found once, by sampling the cluster.
  function findKnocks(anim) {
    const k = anim.d.knock, hits = {}, touching = {};
    for (const a of anim.actors) { hits[a.name] = []; touching[a.name] = false; }
    const by = anim.actors.find(a => a.name === k.by);
    for (let ts = 0; ts <= anim.end; ts += k.step) {
      const q = key(anim, by.keys, ts), A = q.a, B = q.b;
      const bw = lerp(A.w, B.w, q.u) / 2 + k.reach, bh = lerp(A.h, B.h, q.u) / 2 + k.reach;
      for (const actor of anim.actors) {
        if (actor.name === k.by) continue;
        const p = key(anim, actor.keys, ts), r = lerp(p.a.w, p.b.w, p.u);
        const dx = p.x - q.x, dy = p.y - q.y;
        const inside = Math.abs(dx) < bw + r && Math.abs(dy) < bh + r;
        if (inside && !touching[actor.name]) {
          let nx = dx / (bw + r), ny = dy / (bh + r);
          if (Math.abs(ny) < k.min_cross) ny = dy >= 0 ? k.cross : -k.cross;
          const len = Math.hypot(nx, ny) || 1, long = bw > k.long_bar, power = long ? k.long_power : k.power;
          hits[actor.name].push({ t: ts, x: (nx / len) * power, y: (ny / len) * power, spin: (nx > 0 ? 1 : -1) * (long ? k.long_spin : k.spin) });
        }
        touching[actor.name] = inside;
      }
    }
    return hits;
  }

  // The knocks' sum on actor `name` at `t`: its offset in design units and its extra turn.
  function knock(anim, name, t) {
    const k = anim.d.knock;
    let x = 0, y = 0, r = 0;
    for (const h of anim.knocks[name] || []) {
      const tau = t - h.t;
      if (tau <= 0 || tau > k.lasts) continue;
      const e = tau * k.rise * Math.exp(1 - tau * k.rise);
      x += h.x * e; y += h.y * e; r += h.spin * e;
    }
    return { x, y, r };
  }

  // ---------- The frame ----------
  function hex(c) { return [parseInt(c.slice(1, 3), 16), parseInt(c.slice(3, 5), 16), parseInt(c.slice(5, 7), 16)]; }

  // The seconds into the loop shown `elapsed` seconds after the window opened: the first
  // frame, held still, with animations turned off.
  function timeAt(anim, elapsed, reduceMotion) {
    return reduceMotion ? 0 : elapsed % anim.d.loop;
  }

  // Milliseconds to the next frame, or null when none is drawn: animations are off, or the
  // window cannot be seen.
  function interval(anim, reduceMotion, visible) {
    return !reduceMotion && visible ? Math.round(1000 / anim.d.frame_rate) : null;
  }

  // The frame at `t` seconds into the loop, for a view of `width` by `height` device pixels at
  // `dpi`, in the dark theme or not: its background and its drawing commands, back to front.
  function frame(anim, t, width, height, dpi, dark) {
    const d = anim.d, pal = d.palette[dark ? "dark" : "light"], c = d.cluster, S = c.scale;
    const U = Math.min(width, height) / d.design_box;
    const cx = width / 2, cy = height / 2, hx = width / 2, hy = height / 2;
    const out = [];
    const rgb = name => hex(pal[name]);
    const mix = (a, b, u) => { const A = rgb(a), B = rgb(b); return A.map((v, i) => Math.round(lerp(v, B[i], u))); };

    function place(x, y, rot, lx, ly) {
      const cs = Math.cos(rot), sn = Math.sin(rot);
      return [x + lx * cs - ly * sn, y + lx * sn + ly * cs];
    }
    function outline(rad, size, x, y, rot, color) {
      if (!(size > 0)) return;
      const N = rad.length;
      const longest = Math.max(...rad) * size * TAU / N;
      const split = Math.min(MAX_SPLIT, Math.max(1, Math.ceil(longest / MAX_EDGE)));
      const points = [];
      for (let i = 0; i < N; i++)
        for (let j = 0; j < split; j++) {
          const f = j / split, a = ((i + f) / N) * TAU, r = lerp(rad[i], rad[(i + 1) % N], f) * size;
          points.push(place(x, y, rot, r * Math.cos(a), r * Math.sin(a)));
        }
      out.push({ shape: "polygon", points, paint: "fill", color, opacity: 1 });
    }
    function half(radius, drop, x, y, rot, color) {
      if (!(radius > 0)) return;
      out.push({ shape: "half_disc", cx: x, cy: y, rotation: rot, radius, drop: drop * radius, paint: "fill", color, opacity: 1 });
    }
    function line(w, h, x, y, rot, color, sc) {
      if (!(sc > 0)) return;
      const W = w * U * S * sc, H = h * U * S * sc;
      out.push({ shape: "round_rect", cx: x, cy: y, rotation: rot, width: W, height: H, radius: Math.min(W, H) / 2,
        paint: { stroke: c.line_width * U * sc }, color, opacity: 1 });
    }
    function kind(k, w, h, x, y, rot, color, sc) {
      if (k === "line") return line(w, h, x, y, rot, color, sc);
      if (k === "half") return half(w * U * S * sc, HALF_DROP_CLUSTER, x, y, rot, color);
      outline(anim.outline(k), w * U * S * sc, x, y, rot, color);
    }
    function actor(name, keys, t, k) {
      const q = key(anim, keys, t), A = q.a, B = q.b, kn = knock(anim, name, t);
      const rot = q.r + kn.r, col = mix(A.c, B.c, q.u);
      const x = cx + (q.x + kn.x) * U * S * k, y = cy + (q.y + kn.y) * U * S * k;
      if (A.k === B.k && A.k === "line") return line(lerp(A.w, B.w, q.u), lerp(A.h, B.h, q.u), x, y, rot, col, k);
      if (A.k === B.k) return kind(A.k, lerp(A.w, B.w, q.u), 0, x, y, rot, col, k);
      if (isOutline(A.k) && isOutline(B.k)) {
        const ra = anim.outline(A.k), rb = anim.outline(B.k);
        return outline(ra.map((r, i) => lerp(r, rb[i], q.u)), lerp(A.w, B.w, q.u) * U * S * k, x, y, rot, col);
      }
      // Different kinds: the old one shrinks away and the new one grows in, crossing at the middle.
      const s0 = 1 - io(clamp(q.u * 2)), s1 = io(clamp(q.u * 2 - 1));
      if (s0 > 0.01) kind(A.k, A.w, A.h, x, y, rot, rgb(A.c), s0 * k);
      if (s1 > 0.01) kind(B.k, B.w, B.h, x, y, rot, rgb(B.c), s1 * k);
    }

    const tl = d.timeline, end = anim.end;
    const T = { gather: end, seed: end + tl.seed, field: end + tl.field, hero: end + tl.hero, clear: end + tl.clear, home: end + tl.home };
    const s = d.seed, seedColor = rgb(s.color);
    if (t < T.seed || t >= T.home) {
      // The cluster, or the cluster popping back out of the seed at the end of the loop.
      const homeU = clamp((t - T.home) / (d.loop - T.home));
      const outOfSeed = t >= T.home ? back(homeU, d.home.overshoot) : 1;
      const intoSeed = t >= T.gather && t < T.seed ? io(clamp((t - T.gather) / (T.seed - T.gather))) : 0;
      const k = t >= T.home ? outOfSeed : 1 - intoSeed;
      const tt = t >= T.home ? 0 : Math.min(t, end);
      for (const a of anim.actors) actor(a.name, a.keys, tt, Math.max(0, k));
      const seedS = t >= T.home ? 1 - clamp(homeU * d.home.seed_fade) : intoSeed;
      if (seedS > 0.01) outline(anim.outline(s.kind), s.size * S * io(seedS) * U, cx, cy, 0, seedColor);
    } else if (t < T.field) {
      // The seed: it turns into its morph, splits in two, and comes back.
      const u = (t - T.seed) / (T.field - T.seed);
      const from = anim.outline(s.kind), to = anim.outline(s.morph), twinRad = anim.outline(s.twin);
      let rad = from, two = 0;
      if (u < s.morph_end) rad = from.map((r, i) => lerp(r, to[i], io(u / s.morph_end)));
      else if (u < s.split_end) { rad = to; two = io((u - s.morph_end) / (s.split_end - s.morph_end)); }
      else {
        const home = io((u - s.split_end) / (1 - s.split_end));
        rad = to.map((r, i) => lerp(r, from[i], home)); two = 1 - home;
      }
      const size = s.size + s.breath * Math.sin(u * Math.PI);
      if (two > 0) {
        outline(rad.map((r, i) => lerp(r, twinRad[i], two)), size * S * (1 - s.main_shrink * two) * U,
          cx + s.main_offset[0] * U * two, cy + s.main_offset[1] * U * two, u * s.turn, seedColor);
        outline(twinRad, size * S * s.twin_size * two * U, cx + s.twin_offset[0] * U * two, cy + s.twin_offset[1] * U * two, 0, seedColor);
      } else outline(rad, size * S * U, cx, cy, u * s.turn, seedColor);
    }
    if (t >= T.field && t < T.home) {
      // The field pops in waves from the seed, holds, then clears in reverse.
      const f = d.field;
      const clearU = clamp((t - T.clear) / (T.home - T.clear));
      anim.field.forEach((it, i) => {
        const first = i === 0;
        const delay = first ? 0 : f.first_delay + (it.dist / anim.maxDist) * f.spread;
        const p = clamp((t - T.field - delay) / f.pop);
        const gone = clamp((clearU - (1 - it.dist / anim.maxDist) * f.clear_stagger) / f.clear_duration);
        const sc = back(p, f.overshoot) * (1 - in3(gone));
        if (sc <= 0.005) return;
        // The first item is the seed itself: it travels from the centre to its place.
        const tx = cx + it.x * hx, ty = cy + it.y * hy, m = first ? io(p) : 1;
        const x = first ? lerp(cx, tx, m) : tx;
        const y = (first ? lerp(cy, ty, m) : ty) + Math.sin(t * f.bob_speed + it.wob) * f.bob * U;
        const size = (first ? lerp(f.travel_from * S, it.size, m) : it.size) * sc * U;
        const rot = it.turn + (1 - clamp(p)) * f.settle_turn + Math.sin(t * f.sway_speed + it.wob) * f.sway;
        const color = rgb(it.color);
        if (it.kind === "half") half(size, HALF_DROP_FIELD, x, y, rot, color);
        else outline(anim.outline(it.kind), size, x, y, rot, color);
      });
      // The hero, last, breathing in the middle.
      const h = d.hero;
      const hp = clamp((t - T.hero) / h.pop), hout = clamp((clearU - h.clear_from) / h.clear_duration);
      const hs = back(hp, h.overshoot) * (1 - in3(hout));
      if (hs > 0.005) {
        const blob = Array.from({ length: anim.N }, (_, i) => {
          const a = (i / anim.N) * TAU;
          let r = 1;
          for (const w of h.waves) r += w.amplitude * (w.wave === "cos" ? Math.cos : Math.sin)(w.lobes * a + t * w.speed);
          return r;
        });
        outline(blob, h.size * hs * U, cx, cy + h.y * hy, t * h.spin, rgb(h.color));
      }
      // As the field clears, the seed grows back in the middle for the cluster to come out of.
      if (clearU > f.seed_back_from)
        outline(anim.outline(s.kind), s.size * S * io((clearU - f.seed_back_from) / (1 - f.seed_back_from)) * U, cx, cy, 0, seedColor);
    }
    return { background: rgb("background"), commands: out };
  }

  // Draws `f` on a 2D canvas context whose units are device pixels.
  function draw(g, f, width, height) {
    g.save();
    g.setTransform(1, 0, 0, 1, 0, 0);
    g.fillStyle = `rgb(${f.background.join(",")})`;
    g.fillRect(0, 0, width, height);
    for (const c of f.commands) {
      g.globalAlpha = c.opacity;
      const style = `rgb(${c.color.join(",")})`;
      g.beginPath();
      if (c.shape === "polygon") {
        c.points.forEach(([x, y], i) => (i ? g.lineTo(x, y) : g.moveTo(x, y)));
        g.closePath();
        g.setTransform(1, 0, 0, 1, 0, 0);
      } else {
        g.setTransform(Math.cos(c.rotation), Math.sin(c.rotation), -Math.sin(c.rotation), Math.cos(c.rotation), c.cx, c.cy);
        if (c.shape === "round_rect") g.roundRect(-c.width / 2, -c.height / 2, c.width, c.height, c.radius);
        else { g.arc(0, c.drop, c.radius, Math.PI, 0); g.closePath(); }
      }
      if (c.paint === "fill") { g.fillStyle = style; g.fill(); }
      else { g.lineWidth = c.paint.stroke; g.strokeStyle = style; g.stroke(); }
      g.setTransform(1, 0, 0, 1, 0, 0);
    }
    g.restore();
  }

  const api = { parse, frame, draw, timeAt, interval, knock, MAX_EDGE, MAX_SPLIT };
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.BootAnimation = api;
})(typeof globalThis !== "undefined" ? globalThis : this);
