# The boot animation file

`boot-animation.json` is the motion of the animation the waiting window shows while Android
starts. Every number of it lives here. The host core embeds the file when it is built
(`dsa/host/core/src/compositor/boot_animation.rs`), and the preview in
`dsa/host/core/tools/boot-animation-preview/` reads the same file, so an edit can be seen
before anything is built.

The code knows only the kinds and the rules. The kinds are `line`, `half` and the filled
outlines. The rules are how an actor hops, how a kind swaps or morphs, how a knock is found and
springs back, how the field pops in waves and clears, and how the loop closes. Everything else
is data. An unknown key, a missing key, a name that points at nothing or a time out of order is
refused with the path of the key and the reason.

## Units

- Time is in seconds, except the cluster's keys, which are in beats (`cluster.beat` seconds).
- Positions and sizes of the cluster and the seed are design units. A unit is the window's
  shorter side divided by `design_box`, so the picture scales with the window and its DPI.
  The cluster is drawn `cluster.scale` times larger than its units.
- Field positions are shares of half the window (`-1` is the left or top edge, `1` the right or
  bottom edge). Field and hero sizes are design units.
- Turns are radians, clockwise on the screen.
- Colours are names from `palette`. Each theme has the same names, and `background` is the
  window's background.

## Keys

| Key | What it is |
| --- | --- |
| `schema` | Always `1`. |
| `loop` | One turn of the loop, in seconds. The frame at `loop` is the frame at 0. |
| `frame_rate` | Frames a second while the window is seen (1 to 240). |
| `design_box` | The window's shorter side in design units. |
| `outline_points` | The radii of every filled outline (8 to 4096). Two outlines morph point by point. |
| `palette.light`, `palette.dark` | `"#RRGGBB"` by name, the same names in both. |
| `cluster.scale` | How much larger the cluster is drawn than its units. |
| `cluster.line_width` | The stroke of a `line` actor, in design units. |
| `cluster.beat`, `cluster.hop` | Seconds a beat, and how long a hop to the next key takes (it ends on the key). |
| `cluster.beats` | The cluster's length in beats. The seed follows it. |
| `cluster.slots` | Named places, `[x, y]` in design units from the window's centre. |
| `cluster.actors[]` | `name` and `keys`, drawn in this order. |
| `keys[]` | `beat` (the first 0, then later each), `slot`, `kind`, `w`, `h`, `turn`, `color`. |
| `knock` | `by`: the actor whose outline knocks the others. `step`: how finely contacts are looked for. `reach`: how far the outline reaches past its box. `long_bar`: from what half width it is the long bar. `power`, `spin` (and `long_power`, `long_spin` for the long bar): the push in units and the turn. `min_cross`, `cross`: a push that is mostly along the bar gets this much across it. `rise`: how fast a knock peaks (at `1 / rise` seconds). `lasts`: how long it counts. |
| `timeline` | Seconds after the cluster's last beat: `seed` (the cluster has gathered into the seed), `field` (the field starts), `hero` (the big shape pops), `clear` (the field starts to clear), `home` (the cluster pops back out). |
| `seed` | `color`, `kind`, the `morph` it turns into and the `twin` it splits off. `size` and `breath` (its swell), `turn` over the seed, `morph_end` and `split_end` as shares of the seed's time, `main_offset`, `main_shrink`, `twin_offset`, `twin_size` of the split. |
| `field` | `pop` and `overshoot` of each item's pop, `first_delay` and `spread` of the waves (by distance from the first item, `wave_y_weight` weighing height), `travel_from` (the seed's size when the first item leaves the centre), `settle_turn`, `bob_speed`, `bob`, `sway_speed`, `sway`, `wobble_step`, `wobble_wrap` of the idle motion, `clear_stagger`, `clear_duration` of the clearing, `seed_back_from` (share of the clearing when the seed grows back). |
| `field.items[]` | `kind` (a filled outline or `half`), `color`, `x`, `y`, `size`, `turn`. The first is where the seed goes. |
| `hero` | `color`, `pop`, `overshoot`, `clear_from`, `clear_duration`, `size`, `y` (share of half the height below the centre), `spin` (radians a second) and `waves`: each `amplitude`, `lobes`, `speed` and `wave` (`"cos"` or `"sin"`) added to its unit radius. |
| `home` | `overshoot` of the cluster popping out, and `seed_fade` (how fast the seed goes). |

## Kinds

- `line`: an outlined rounded rectangle `w` by `h`, its corners half the shorter side: a ring
  when `w` equals `h`, a pill, or the long bar.
- `half`: an exact semicircle of radius `w`, flat side down.
- Filled outlines: `circle`, `scallop`, `flower`, `cloud`, `clover`, `bean`, `rsquare`, `tri`,
  `fan`, `leaf` and `pill<k>` (a filled pill `k` times as long as high, `k` at least 1), of
  radius `w` (`size` in the field).

Between two keys of the same kind an actor changes smoothly. Between two filled outlines it
morphs point by point. Between other kinds the old one shrinks away and the new one grows in,
crossing at the hop's middle.
