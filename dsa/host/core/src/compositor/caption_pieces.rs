//! How a task window's title bar keeps its buttons at the window's right edge while the window
//! takes a new size, in the same composition frame as the window's content.
//!
//! The title bar is drawn on the CPU and handed to the compositor as an image, which a
//! compositor shows as soon as it gets it, apart from the commit that moves and sizes the
//! window's content. Drawn as one image as wide as the window, with its buttons at the image's
//! right end, it can only follow a new width once it is drawn again at that width: the
//! window's content goes up at the new size first, the buttons stay where the old right edge
//! was for a frame or more, and then jump. Drawing it again before the content's commit does
//! not help either: the image goes up on its own, and the drawing (laying out the name,
//! filling the band, sending the image to the compositor) delays the window taking its size
//! long enough for the app's frame of that size to come first and be taken for its old drawing.
//!
//! So the image is drawn in pieces side by side ([`paint_caption_image`]), and the window
//! shows them as three visuals of the same image:
//!
//! - one column of the band's fill at the image's left end ([`FILL_COLUMN`]); its visual
//!   stretches it under the whole title bar ([`FILL_STRETCH`]), so wherever the band drawn for
//!   another width or scale does not reach, the band's colour shows, never a gap;
//! - the buttons, right-aligned in a slot ([`buttons_slot`]), drawn twice when the title bar
//!   has a maximise button: once with Maximize in the middle, once with Restore. Their visual
//!   shows one of the two slots, placed so the slot ends at the window's right edge;
//! - the rest of the band (fill, icon or back arrow, name), after the slots; its visual is
//!   placed so the band starts at the window's left edge, and cut where the buttons begin.
//!
//! Where each visual goes depends only on the window's width, whether its middle button
//! restores, and the slot ([`place_caption`]), never on the image's content. A new width or a
//! maximise is a new placement, which the window commits together with its content: nothing
//! is drawn and nothing waits for it, and the middle button is right in the first frame the
//! window shows at its new state. The band is drawn again afterwards, as before, for the
//! name's new box; until then the band drawn for the old width shows, cut before the buttons,
//! and the stretched fill column carries the band's colour on to them. The slot keeps its
//! width at every scale the window can take, so a title bar drawn again at another scale,
//! which the compositor shows before the window commits its placement, still has its buttons
//! end where the committed placement ends the slot: at the window's right edge.
//!
//! [`CaptionFollow`] keeps the placement and what was drawn for one window, and says for the
//! resize trace when the buttons were placed against the content.

use std::time::{Duration, Instant};

use super::caption::{
    band_base, paint_band, paint_buttons_on_band, CaptionLayout, CaptionPalette, CaptionState,
    TitleBarContent,
};
use crate::resize_trace::millis;

/// The resize trace stage that says, for each new width, where the buttons were placed and
/// whether the content's commit carried them.
pub const CAPTION_STAGE: &str = "app.caption";

/// The resize trace stage that says when the band was drawn again for a new width, against the
/// commit that placed the buttons there.
pub const CAPTION_DRAWN_STAGE: &str = "app.caption_drawn";

/// The image's column that holds only the band's fill (transparent when the band has none).
/// It is at the same place in every image, so a placement committed for one image shows the
/// fill of any image drawn after it.
pub const FILL_COLUMN: u32 = 0;

/// How many times the fill column is stretched across: wider than any window can be, so the
/// stretched column reaches every width the window takes before the band is drawn again, and
/// its placement never changes. The window cuts it at its own edge.
pub const FILL_STRETCH: f32 = 65_536.0;

/// How many columns the image starts with before the buttons' slots: the fill column.
const FILL_COLUMNS: u32 = FILL_COLUMN + 1;

/// How a title bar image is laid out: the fill column, the buttons in one slot (or two: with
/// Maximize, then with Restore), and the band after them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptionPieces {
    /// The width of each slot that holds the buttons, right-aligned.
    pub slot: u32,
    /// The width of the buttons in it.
    pub buttons: u32,
    /// The width of the band after the slots: the window's width it was drawn for.
    pub band: u32,
    /// The image's height: the title bar's.
    pub height: u32,
    /// Whether the buttons are drawn twice, with Maximize and with Restore in the middle: the
    /// title bar has a maximise button.
    pub restore_slot: bool,
}

impl CaptionPieces {
    /// The image's width and height.
    pub fn size(&self) -> (u32, u32) {
        (self.band_start() + self.band, self.height)
    }

    /// How many slots of buttons the image holds.
    fn slots(&self) -> u32 {
        if self.restore_slot {
            2
        } else {
            1
        }
    }

    /// Where the slot whose middle button restores (`restores`), or maximises, starts in the
    /// image. A title bar without a maximise button has one slot.
    pub fn slot_start(&self, restores: bool) -> u32 {
        if restores && self.restore_slot {
            FILL_COLUMNS + self.slot
        } else {
            FILL_COLUMNS
        }
    }

    /// Where the band starts in the image.
    pub fn band_start(&self) -> u32 {
        FILL_COLUMNS + self.slots() * self.slot
    }
}

/// A title bar drawn for a window to place in pieces ([`place_caption`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionImage {
    /// Rows of premultiplied BGRA pixels, [`CaptionPieces::size`].
    pub pixels: Vec<u8>,
    pub pieces: CaptionPieces,
}

/// The width of the slot that holds the buttons of a title bar laid out as `layout`: as wide as
/// they are at `highest_dpi` (the highest scale of the monitors the window can move to), and
/// never narrower than the slot the window has already placed (`slot_before`, 0 before any),
/// so it stays the same when the window moves between monitors of different scales.
pub fn buttons_slot(layout: &CaptionLayout, highest_dpi: u32, slot_before: u32) -> u32 {
    let mut at_highest = CaptionLayout::new(0, layout.height, highest_dpi, 0);
    at_highest.maximize = layout.maximize;
    layout
        .buttons_width()
        .max(at_highest.buttons_width())
        .max(slot_before)
}

/// The title bar laid out as `layout` as one image of pieces: the band's fill in one column,
/// the buttons over the band's fill, right-aligned in a `slot` (widened to the buttons if
/// narrower), once with Maximize and once with Restore when the layout has a maximise button,
/// then the band without its buttons, `layout.width` wide. `state.maximized` does not change
/// the image: the placement picks the slot. Placed by [`place_caption`], the pieces show
/// exactly what [`paint_title_bar`](super::caption::paint_title_bar) draws.
pub fn paint_caption_image(
    layout: &CaptionLayout,
    dpi: u32,
    palette: &CaptionPalette,
    state: &CaptionState,
    content: &TitleBarContent,
    slot: u32,
) -> CaptionImage {
    let buttons = layout.buttons_width();
    let pieces = CaptionPieces {
        slot: slot.max(buttons),
        buttons,
        band: layout.width,
        height: layout.height,
        restore_slot: layout.maximize,
    };
    let (width, height) = pieces.size();
    let (width, height) = (width as usize, height as usize);
    let mut pixels = vec![0u8; width * height * 4];
    let base = band_base(palette, content);
    for y in 0..height {
        let at = (y * width + FILL_COLUMN as usize) * 4;
        pixels[at..at + 4].copy_from_slice(&base);
    }
    let (slot, buttons) = (pieces.slot as usize, buttons as usize);
    let pictures: &[bool] = if pieces.restore_slot {
        &[false, true]
    } else {
        &[state.maximized]
    };
    for &restores in pictures {
        let state = CaptionState {
            maximized: restores,
            ..*state
        };
        let strip = paint_buttons_on_band(layout, dpi, palette, &state, content);
        let start = pieces.slot_start(restores) as usize + slot - buttons;
        for y in 0..height {
            let left = (y * width + start) * 4;
            pixels[left..left + buttons * 4]
                .copy_from_slice(&strip[y * buttons * 4..(y + 1) * buttons * 4]);
        }
    }
    let band = paint_band(layout, dpi, palette, state, content);
    let (band_start, band_width) = (pieces.band_start() as usize, layout.width as usize);
    for y in 0..height {
        let start = (y * width + band_start) * 4;
        pixels[start..start + band_width * 4]
            .copy_from_slice(&band[y * band_width * 4..(y + 1) * band_width * 4]);
    }
    CaptionImage { pixels, pieces }
}

/// Where a window shows the visuals of a title bar image laid out as `pieces`. Offsets are
/// window pixels from the client area's left edge; clips are the image's columns each visual
/// shows, before its offset. The fill column's visual is the same in every placement: column
/// [`FILL_COLUMN`] stretched [`FILL_STRETCH`] times from the window's left edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptionPlacement {
    /// The window's width it is for.
    pub width: u32,
    /// Whether the buttons' visual shows the slot with Restore in the middle.
    pub restores: bool,
    /// The buttons' visual: the image's left edge, so the slot shown ends at the window's
    /// right edge.
    pub buttons_offset: i32,
    /// The columns of the image the buttons' visual shows: one slot.
    pub buttons_clip: (i32, i32),
    /// The band's visual: the image's left edge, so the band starts at the window's left edge.
    pub band_offset: i32,
    /// The columns of the image the band's visual shows: from the band's start to where the
    /// buttons begin in the window. A band drawn for a wider window is cut there, so its name
    /// never runs under the buttons; one drawn for a narrower window ends where it ends, and
    /// the stretched fill column shows on from there.
    pub band_clip: (i32, i32),
}

impl CaptionPlacement {
    /// Where the buttons end in the window: its right edge.
    pub fn buttons_right(&self) -> i32 {
        self.buttons_offset + self.buttons_clip.1
    }
}

/// Where a window `width` pixels wide whose middle button restores it (`restores`: it is
/// maximized or fills its monitor) shows the title bar image laid out as `pieces`. It depends
/// on the width, the window's state, the slot and the buttons alone, so it can be committed
/// with the window's content before the band is drawn again at the new width or state.
pub fn place_caption(pieces: CaptionPieces, width: u32, restores: bool) -> CaptionPlacement {
    let slot = pieces.slot as i32;
    let start = pieces.slot_start(restores) as i32;
    let band_start = pieces.band_start() as i32;
    let width_px = width as i32;
    let buttons_left = width_px - pieces.buttons as i32;
    CaptionPlacement {
        width,
        restores: restores && pieces.restore_slot,
        buttons_offset: width_px - (start + slot),
        buttons_clip: (start, start + slot),
        band_offset: -band_start,
        band_clip: (band_start, band_start + buttons_left.max(0)),
    }
}

/// One window's title bar placement, against its content's commits, for the resize trace.
#[derive(Debug, Clone, Default)]
pub struct CaptionFollow {
    /// How the image shown now is laid out, once one is.
    pieces: Option<CaptionPieces>,
    /// The placement last set on the visuals.
    placed: Option<CaptionPlacement>,
    /// A width the buttons moved to with the content, and when that was committed, until the
    /// band is drawn at that width.
    owed: Option<(Instant, u32)>,
}

impl CaptionFollow {
    pub fn new() -> CaptionFollow {
        CaptionFollow::default()
    }

    /// How the image shown now is laid out.
    pub fn pieces(&self) -> Option<CaptionPieces> {
        self.pieces
    }

    /// The placement last set on the visuals.
    pub fn placed(&self) -> Option<CaptionPlacement> {
        self.placed
    }

    /// The slot the window has placed, 0 before any, for [`buttons_slot`].
    pub fn slot(&self) -> u32 {
        self.pieces.map_or(0, |pieces| pieces.slot)
    }

    /// A title bar laid out as `pieces` was drawn for a window `width` pixels wide, whose
    /// middle button restores it or not (`restores`), at `now`. Returns its placement, and how
    /// long after the content's commit at that width it came when the buttons were moved there
    /// before it was drawn.
    pub fn drawn(
        &mut self,
        pieces: CaptionPieces,
        width: u32,
        restores: bool,
        now: Instant,
    ) -> (CaptionPlacement, Option<Duration>) {
        self.pieces = Some(pieces);
        let placement = place_caption(pieces, width, restores);
        self.placed = Some(placement);
        let behind = match self.owed {
            Some((at, owed)) if owed == pieces.band => {
                self.owed = None;
                Some(now.saturating_duration_since(at))
            }
            _ => None,
        };
        (placement, behind)
    }

    /// The window's client area is `width` pixels wide now, and its middle button restores it
    /// or not (`restores`). Returns the placement the content's commit carries, or `None` when
    /// there is no title bar or it is already placed so.
    pub fn resized(&mut self, width: u32, restores: bool) -> Option<CaptionPlacement> {
        let pieces = self.pieces?;
        let placement = place_caption(pieces, width, restores);
        if self.placed == Some(placement) {
            return None;
        }
        self.placed = Some(placement);
        Some(placement)
    }

    /// The content's commit that carried `placement` went out at `now` (`committed`), or did
    /// not and the next commit carries it. Returns the resize trace line's detail.
    pub fn moved(&mut self, placement: CaptionPlacement, committed: bool, now: Instant) -> String {
        let band = self.pieces.map_or(0, |pieces| pieces.band);
        if committed && band != placement.width {
            self.owed = Some((now, placement.width));
        }
        moved_detail(placement, band, committed)
    }

    /// The window lets its title bar go (it is gone, or its compositor was made again and draws
    /// it anew).
    pub fn forget(&mut self) {
        *self = CaptionFollow::default();
    }
}

/// The detail of the [`CAPTION_STAGE`] line for buttons placed by `placement` over a band drawn
/// for a window `band` pixels wide: `placed=with_content` when the content's commit carried
/// them, `placed=next_commit` when nothing else changed and the band's drawing commits them,
/// and which middle button they show.
pub fn moved_detail(placement: CaptionPlacement, band: u32, committed: bool) -> String {
    let placed = if committed {
        "with_content"
    } else {
        "next_commit"
    };
    let middle = if placement.restores {
        "restore"
    } else {
        "maximize"
    };
    format!(
        "placed={placed} buttons_right={} window_width={} band_drawn_for={band} middle={middle}",
        placement.buttons_right(),
        placement.width
    )
}

/// The detail of the [`CAPTION_DRAWN_STAGE`] line for a band drawn for a window `width` pixels
/// wide `behind` the commit that moved the buttons there.
pub fn drawn_detail(width: u32, behind: Duration) -> String {
    format!("band_width={width} after_content_ms={}", millis(behind))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::caption::{
        paint_title_bar, BackButton, CaptionButton, CaptionPalette, CaptionTone,
    };

    /// What a compositor shows in the band of a window `width` pixels wide: the fill column
    /// stretched across the window, the band's visual over it, then the buttons' visual over
    /// both, as `placement` places them, from `image`. A column no visual covers is
    /// transparent.
    fn composed(image: &CaptionImage, placement: CaptionPlacement, width: u32) -> Vec<u8> {
        let (image_width, height) = image.pieces.size();
        let (image_width, height, width) = (image_width as i32, height as usize, width as usize);
        let mut out = vec![0u8; width * height * 4];
        let pixel = |column: i32, y: usize| {
            let at = (y * image_width as usize + column as usize) * 4;
            [
                image.pixels[at],
                image.pixels[at + 1],
                image.pixels[at + 2],
                image.pixels[at + 3],
            ]
        };
        let blend = |out: &mut [u8], x: usize, y: usize, top: [u8; 4]| {
            let at = (y * width + x) * 4;
            let alpha = f64::from(top[3]) / 255.0;
            for channel in 0..4 {
                let under = f64::from(out[at + channel]);
                let mixed = f64::from(top[channel]) + under * (1.0 - alpha);
                out[at + channel] = mixed.round().clamp(0.0, 255.0) as u8;
            }
        };
        // The fill column, stretched from the window's left edge past its right one.
        assert!(FILL_STRETCH as usize >= width);
        for x in 0..width {
            for y in 0..height {
                blend(&mut out, x, y, pixel(FILL_COLUMN as i32, y));
            }
        }
        for (offset, clip) in [
            (placement.band_offset, placement.band_clip),
            (placement.buttons_offset, placement.buttons_clip),
        ] {
            for x in 0..width as i32 {
                let column = x - offset;
                if column < clip.0 || column >= clip.1 || column < 0 || column >= image_width {
                    continue;
                }
                for y in 0..height {
                    blend(&mut out, x as usize, y, pixel(column, y));
                }
            }
        }
        out
    }

    fn layout(width: u32, dpi: u32) -> CaptionLayout {
        let height = crate::compositor::caption::scaled(32, dpi);
        CaptionLayout::new(width, height, dpi, 0)
    }

    /// A band of the app's colour with an icon and a name, for the pixels to tell the pieces
    /// apart.
    fn title(layout: &CaptionLayout) -> Vec<u8> {
        let (_, _, width, height) = layout.title_rect().unwrap_or((0, 0, 0, 0));
        (0..width * height).map(|i| (i % 251) as u8).collect()
    }

    fn icon(layout: &CaptionLayout) -> Vec<u8> {
        vec![200u8; (layout.icon * layout.icon * 4) as usize]
    }

    /// The column, counted from the window's left edge, where the close button's background
    /// ends in `pixels` of a window `width` wide while the pointer is over it: one past the
    /// last column with the close button's red.
    fn close_right(pixels: &[u8], width: u32, row: usize) -> i32 {
        let red = 0xC4;
        let mut right = -1;
        for x in 0..width as usize {
            let at = (row * width as usize + x) * 4;
            // BGRA: red in the third byte, little green and blue.
            if pixels[at + 2] == red && pixels[at + 1] < 0x40 && pixels[at + 3] == 0xFF {
                right = x as i32 + 1;
            }
        }
        right
    }

    const STATES: [CaptionState; 3] = [
        CaptionState {
            hovered: None,
            pressed: None,
            maximized: false,
            active: true,
        },
        CaptionState {
            hovered: Some(CaptionButton::Close),
            pressed: None,
            maximized: true,
            active: true,
        },
        CaptionState {
            hovered: Some(CaptionButton::Maximize),
            pressed: None,
            maximized: false,
            active: false,
        },
    ];

    /// The band's colour the tests fill with, 0xAARRGGBB, and its premultiplied BGRA pixel.
    const FILL: u32 = 0xFF30_3030;
    const FILL_PIXEL: [u8; 4] = [0x30, 0x30, 0x30, 0xFF];

    #[test]
    fn fr22_the_pieces_show_the_whole_title_bar_at_every_width_and_scale() {
        // Placed for the width and the state they were drawn at, the fill, the band and the
        // buttons show exactly the title bar drawn as one image: its look and its buttons do
        // not change.
        for dpi in [96, 120, 144, 192] {
            for width in [60, 140, 300, 641, 1280, 2880] {
                let layout = layout(width, dpi);
                let title = title(&layout);
                let icon = icon(&layout);
                for (index, state) in STATES.iter().enumerate() {
                    for (fill, tone) in [
                        (None, CaptionTone::DarkGlyphs),
                        (Some(0xFF20_6040), CaptionTone::LightGlyphs),
                    ] {
                        let palette = CaptionPalette::of(tone);
                        let back = (index == 2).then_some(BackButton::default());
                        let content = TitleBarContent {
                            fill,
                            icon: Some(&icon),
                            title: layout.title_rect().map(|_| title.as_slice()),
                            app_drawn: false,
                            back,
                        };
                        let whole = paint_title_bar(&layout, dpi, &palette, state, &content);
                        let slot = buttons_slot(&layout, 192, 0);
                        let image =
                            paint_caption_image(&layout, dpi, &palette, state, &content, slot);
                        assert_eq!(image.pieces.slot, slot.max(layout.buttons_width()));
                        let placement = place_caption(image.pieces, width, state.maximized);
                        assert_eq!(placement.buttons_right(), width as i32);
                        assert!(
                            composed(&image, placement, width) == whole,
                            "the pieces differ from the title bar at {width} px, {dpi} dpi, \
                             state {index}, fill {fill:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn fr22_a_title_bar_without_a_maximise_button_has_one_slot() {
        let layout = layout(800, 96).without_maximize();
        let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
        let content = TitleBarContent::default();
        let image = paint_caption_image(&layout, 96, &palette, &STATES[1], &content, 0);
        assert!(!image.pieces.restore_slot);
        assert_eq!(image.pieces.size().0, 1 + layout.buttons_width() + 800);
        for restores in [false, true] {
            let placement = place_caption(image.pieces, 800, restores);
            assert!(!placement.restores);
            assert_eq!(
                composed(&image, placement, 800),
                paint_title_bar(&layout, 96, &palette, &STATES[1], &content)
            );
        }
    }

    #[test]
    fn fr22_the_buttons_reach_a_new_right_edge_before_the_band_is_drawn_again() {
        // An edge drag, a snap, a maximise and a restore: the window's content takes the new
        // width, and the buttons move with it, from the image drawn for the old width. Every
        // pixel of the buttons is where the title bar drawn at the new width has it.
        for dpi in [96, 120, 192] {
            for (old, new) in [
                (800, 812),
                (812, 800),
                (1041, 2880),
                (2880, 1041),
                (1280, 2560),
                (700, 1400),
                (300, 120),
            ] {
                let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
                let state = STATES[1];
                let before = layout(old, dpi);
                let after = layout(new, dpi);
                let (title_before, icon_before) = (title(&before), icon(&before));
                let slot = buttons_slot(&before, 192, 0);
                let image = paint_caption_image(
                    &before,
                    dpi,
                    &palette,
                    &state,
                    &content(&before, &title_before, &icon_before),
                    slot,
                );
                let mut follow = CaptionFollow::new();
                follow.drawn(image.pieces, old, state.maximized, Instant::now());
                let placement = follow
                    .resized(new, state.maximized)
                    .expect("a new width moves the buttons");
                let shown = composed(&image, placement, new);
                let (title_after, icon_after) = (title(&after), icon(&after));
                let target = paint_title_bar(
                    &after,
                    dpi,
                    &palette,
                    &state,
                    &content(&after, &title_after, &icon_after),
                );
                let buttons_left = after.buttons_left().max(0) as usize;
                for y in 0..after.height as usize {
                    for x in buttons_left..new as usize {
                        let at = (y * new as usize + x) * 4;
                        assert_eq!(
                            shown[at..at + 4],
                            target[at..at + 4],
                            "{old} to {new} px at {dpi} dpi: pixel {x},{y} of the buttons"
                        );
                    }
                }
                assert_eq!(
                    close_right(&shown, new, after.height as usize / 4),
                    new as i32
                );
                // The band drawn for the old width never runs under the buttons: it is cut where
                // they begin.
                assert!(placement.band_clip.1 - placement.band_clip.0 <= buttons_left as i32);
            }
        }
    }

    #[test]
    fn fr4_a_maximise_and_a_restore_show_the_new_middle_button_in_the_commit_that_takes_the_size() {
        // The window maximises (or restores, or snaps while maximised): the commit that shows the
        // content at its new size places the buttons from the image drawn before, and the middle
        // button already is Restore (or Maximize again). Every pixel of the buttons is the one
        // the title bar drawn for the new state has.
        for dpi in [96, 144, 192] {
            for (old, new, was, is) in [
                (1041, 2560, false, true),
                (2560, 1041, true, false),
                (1280, 1280, false, true),
                (2560, 2560, true, false),
                (1280, 2560, true, true),
            ] {
                let palette = CaptionPalette::of(CaptionTone::LightGlyphs);
                for hovered in [None, Some(CaptionButton::Maximize)] {
                    let drawn_state = CaptionState {
                        hovered,
                        maximized: was,
                        ..STATES[0]
                    };
                    let before = layout(old, dpi);
                    let after = layout(new, dpi);
                    let (title_before, icon_before) = (title(&before), icon(&before));
                    let image = paint_caption_image(
                        &before,
                        dpi,
                        &palette,
                        &drawn_state,
                        &content(&before, &title_before, &icon_before),
                        buttons_slot(&before, 192, 0),
                    );
                    let mut follow = CaptionFollow::new();
                    follow.drawn(image.pieces, old, was, Instant::now());
                    let placement = follow
                        .resized(new, is)
                        .expect("a new size or state places the buttons again");
                    assert_eq!(placement.restores, is);
                    let shown = composed(&image, placement, new);
                    let (title_after, icon_after) = (title(&after), icon(&after));
                    let target = paint_title_bar(
                        &after,
                        dpi,
                        &palette,
                        &CaptionState {
                            maximized: is,
                            ..drawn_state
                        },
                        &content(&after, &title_after, &icon_after),
                    );
                    let buttons_left = after.buttons_left().max(0) as usize;
                    for y in 0..after.height as usize {
                        for x in buttons_left..new as usize {
                            let at = (y * new as usize + x) * 4;
                            assert_eq!(
                                shown[at..at + 4],
                                target[at..at + 4],
                                "{old} to {new} px at {dpi} dpi, restores {was} to {is}: \
                                 pixel {x},{y} of the buttons"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fr4_a_growing_window_shows_its_band_up_to_the_buttons_before_the_band_is_drawn_again() {
        // The window grows: the band drawn for the old width ends short of the new buttons. The
        // stretched fill column carries the band's colour from there to the buttons, so no
        // column of the title bar is left empty; without a fill the band is transparent there
        // as it is everywhere.
        for dpi in [96, 144, 192] {
            for (old, new, maximized) in [
                (800, 812, false),
                (800, 1600, false),
                (1041, 2880, true),
                (120, 3840, false),
            ] {
                let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
                let state = CaptionState {
                    maximized,
                    ..STATES[0]
                };
                let before = layout(old, dpi);
                let after = layout(new, dpi);
                let (title_before, icon_before) = (title(&before), icon(&before));
                for fill in [Some(FILL), None] {
                    let content = TitleBarContent {
                        fill,
                        ..content(&before, &title_before, &icon_before)
                    };
                    let image = paint_caption_image(
                        &before,
                        dpi,
                        &palette,
                        &state,
                        &content,
                        buttons_slot(&before, 192, 0),
                    );
                    let placement = place_caption(image.pieces, new, maximized);
                    let shown = composed(&image, placement, new);
                    let empty = [0u8; 4];
                    for y in 0..after.height as usize {
                        for x in old as usize..after.buttons_left().max(0) as usize {
                            let at = (y * new as usize + x) * 4;
                            let wanted = if fill.is_some() { FILL_PIXEL } else { empty };
                            assert_eq!(
                                shown[at..at + 4],
                                wanted,
                                "{old} to {new} px at {dpi} dpi, fill {fill:?}: pixel {x},{y} \
                                 between the old band and the buttons"
                            );
                        }
                        if fill.is_some() {
                            for x in 0..new as usize {
                                let at = (y * new as usize + x) * 4;
                                assert_eq!(shown[at + 3], 0xFF, "pixel {x},{y} is not covered");
                            }
                        }
                    }
                }
            }
        }
    }

    /// A band of the app's colour with `title` and `icon` drawn for `layout`.
    fn content<'a>(layout: &CaptionLayout, title: &'a [u8], icon: &'a [u8]) -> TitleBarContent<'a> {
        TitleBarContent {
            fill: Some(FILL),
            icon: Some(icon),
            title: layout.title_rect().map(|_| title),
            app_drawn: false,
            back: None,
        }
    }

    #[test]
    fn fr22_a_title_bar_drawn_at_a_new_scale_keeps_its_buttons_at_the_right_edge_before_it_is_placed(
    ) {
        // A window moves from a 100% monitor to a 200% one. The compositor shows the title bar
        // drawn at 200% at once, while the window still has the placement it committed for the
        // 100% image. The slot is as wide as the buttons at the highest scale, so both images
        // put the buttons' right edge at the slot's end: the window's right edge.
        let width = 1600;
        let old = layout(width, 96);
        let new = layout(width, 192);
        let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
        let state = STATES[1];
        let content = TitleBarContent::default();
        let slot = buttons_slot(&old, 192, 0);
        assert_eq!(slot, new.buttons_width());
        let first = paint_caption_image(&old, 96, &palette, &state, &content, slot);
        let mut follow = CaptionFollow::new();
        let (placement, _) = follow.drawn(first.pieces, width, state.maximized, Instant::now());
        let second = paint_caption_image(
            &new,
            192,
            &palette,
            &state,
            &content,
            buttons_slot(&new, 192, follow.slot()),
        );
        assert_eq!(second.pieces.slot, first.pieces.slot);
        assert_eq!(
            second.pieces.slot_start(true),
            first.pieces.slot_start(true)
        );
        for (image, layout) in [(&first, &old), (&second, &new)] {
            let shown = composed(image, placement, width);
            assert_eq!(
                close_right(&shown, width, layout.height as usize / 4),
                width as i32
            );
        }
        // And back to 100%: the slot never narrows.
        assert_eq!(buttons_slot(&old, 96, second.pieces.slot), slot);
    }

    #[test]
    fn fr22_a_title_bar_drawn_at_a_lower_scale_leaves_no_empty_strip_before_it_is_placed() {
        // A window moves from a 200% monitor to a 100% one. The title bar drawn at 100% shows
        // at once, with the placement committed for the 200% image: the band is cut where the
        // wider buttons began, and the narrower new buttons start further right. Between the
        // two the stretched fill column shows the band's colour, so the title bar has no empty
        // strip; its buttons end at the window's right edge.
        let width = 1600;
        let old = layout(width, 192);
        let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
        for maximized in [false, true] {
            let state = CaptionState {
                hovered: Some(CaptionButton::Close),
                maximized,
                ..STATES[0]
            };
            let (title_old, icon_old) = (title(&old), icon(&old));
            let first = paint_caption_image(
                &old,
                192,
                &palette,
                &state,
                &content(&old, &title_old, &icon_old),
                buttons_slot(&old, 192, 0),
            );
            let mut follow = CaptionFollow::new();
            let (placement, _) = follow.drawn(first.pieces, width, maximized, Instant::now());
            // The window took the 100% height already: the image of the new scale is shorter.
            let new = layout(width, 96);
            let (title_new, icon_new) = (title(&new), icon(&new));
            let second = paint_caption_image(
                &new,
                96,
                &palette,
                &state,
                &content(&new, &title_new, &icon_new),
                buttons_slot(&new, 192, follow.slot()),
            );
            let shown = composed(&second, placement, width);
            for y in 0..new.height as usize {
                for x in 0..width as usize {
                    let at = (y * width as usize + x) * 4;
                    assert_eq!(shown[at + 3], 0xFF, "pixel {x},{y} is empty");
                }
                for x in (width - old.buttons_width()) as usize..new.buttons_left() as usize {
                    let at = (y * width as usize + x) * 4;
                    assert_eq!(shown[at..at + 4], FILL_PIXEL, "pixel {x},{y} of the strip");
                }
            }
            assert_eq!(
                close_right(&shown, width, new.height as usize / 4),
                width as i32
            );
        }
    }

    #[test]
    fn fr22_the_slot_holds_the_buttons_of_every_monitor_scale() {
        let at_100 = layout(800, 96);
        assert_eq!(buttons_slot(&at_100, 96, 0), at_100.buttons_width());
        assert_eq!(
            buttons_slot(&at_100, 144, 0),
            layout(800, 144).buttons_width()
        );
        // A window without a maximise button has a slot for its two buttons.
        let two = at_100.without_maximize();
        assert_eq!(
            buttons_slot(&two, 192, 0),
            2 * layout(800, 192).button_width
        );
        // The scale the window is at counts when it is above every monitor's known one.
        assert_eq!(
            buttons_slot(&layout(800, 240), 96, 0),
            layout(800, 240).buttons_width()
        );
    }

    #[test]
    fn fr22_a_window_narrower_than_its_buttons_shows_them_cut_at_its_left_edge() {
        let width = 80;
        let layout = layout(width, 96);
        let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
        let content = TitleBarContent::default();
        let image = paint_caption_image(&layout, 96, &palette, &STATES[0], &content, 0);
        let placement = place_caption(image.pieces, width, false);
        assert_eq!(
            placement.band_clip.0, placement.band_clip.1,
            "no band shows"
        );
        assert_eq!(
            composed(&image, placement, width),
            paint_title_bar(&layout, 96, &palette, &STATES[0], &content)
        );
    }

    #[test]
    fn fr22_the_image_costs_one_column_and_one_slot_more_than_the_buttons_and_the_band() {
        // What the title bar's image holds besides the band and one slot of buttons: one
        // column of the fill, and the second slot of a window with a maximise button.
        let layout = layout(1280, 96);
        let palette = CaptionPalette::of(CaptionTone::DarkGlyphs);
        let content = TitleBarContent::default();
        let slot = buttons_slot(&layout, 96, 0);
        let image = paint_caption_image(&layout, 96, &palette, &STATES[0], &content, slot);
        assert_eq!(image.pieces.size(), (1 + 2 * 138 + 1280, 32));
        assert_eq!(image.pixels.len(), (1 + 2 * 138 + 1280) * 32 * 4);
    }

    #[test]
    fn fr4_the_resize_trace_says_the_buttons_went_up_with_the_content() {
        let pieces = CaptionPieces {
            slot: 276,
            buttons: 138,
            band: 800,
            height: 32,
            restore_slot: true,
        };
        let mut follow = CaptionFollow::new();
        assert_eq!(follow.resized(800, false), None, "no title bar drawn yet");
        let start = Instant::now();
        let (placement, behind) = follow.drawn(pieces, 800, false, start);
        assert_eq!(placement.buttons_right(), 800);
        assert_eq!(behind, None);
        // The same width and state again place nothing new.
        assert_eq!(follow.resized(800, false), None);
        // A step of a drag: placed with the content's commit.
        let placement = follow
            .resized(812, false)
            .expect("placed for the new width");
        assert_eq!(placement.buttons_offset, 812 - (1 + 276));
        let detail = follow.moved(placement, true, start);
        assert_eq!(
            detail,
            "placed=with_content buttons_right=812 window_width=812 band_drawn_for=800 \
             middle=maximize"
        );
        // The band is drawn at the new width after: how long after the content.
        let later = start + Duration::from_millis(9);
        let (_, behind) = follow.drawn(
            CaptionPieces {
                band: 812,
                ..pieces
            },
            812,
            false,
            later,
        );
        assert_eq!(behind, Some(Duration::from_millis(9)));
        assert_eq!(
            drawn_detail(812, Duration::from_millis(9)),
            "band_width=812 after_content_ms=9.0"
        );
        // A size whose commit had nothing else to show: the band's drawing commits the buttons.
        let placement = follow.resized(820, false).expect("placed");
        assert_eq!(
            follow.moved(placement, false, later),
            "placed=next_commit buttons_right=820 window_width=820 band_drawn_for=812 \
             middle=maximize"
        );
        // A maximise at the same width still places the other slot.
        let placement = follow.resized(820, true).expect("placed for Restore");
        assert_eq!(placement.buttons_offset, 820 - (1 + 2 * 276));
        assert!(follow
            .moved(placement, true, later)
            .ends_with("middle=restore"));
        follow.forget();
        assert_eq!(follow.resized(830, false), None);
    }
}
