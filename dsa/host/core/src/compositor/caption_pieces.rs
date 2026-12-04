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
//! So the image is drawn in two pieces side by side ([`paint_caption_image`]), and the window
//! shows them as two visuals of the same image:
//!
//! - the buttons, right-aligned in a slot at the image's left end ([`buttons_slot`]); their
//!   visual is placed so the slot ends at the window's right edge;
//! - the rest of the band (fill, icon or back arrow, name), after the slot; its visual is
//!   placed so the band starts at the window's left edge, and cut where the buttons begin.
//!
//! Where each visual goes depends only on the window's width and the slot
//! ([`place_caption`]), never on the image's content. A new width is a new placement, which
//! the window commits together with its content: nothing is drawn and nothing waits for it.
//! The band is drawn again afterwards, as before, for the name's new box; until then the band
//! drawn for the old width shows, cut before the buttons. The slot keeps its width at every
//! scale the window can take, so a title bar drawn again at another scale, which the
//! compositor shows before the window commits its placement, still has its buttons end where
//! the committed placement ends the slot: at the window's right edge.
//!
//! [`CaptionFollow`] keeps the placement and what was drawn for one window, and says for the
//! resize trace when the buttons were placed against the content.

use std::time::{Duration, Instant};

use super::caption::{
    paint_band, paint_buttons_on_band, CaptionLayout, CaptionPalette, CaptionState, TitleBarContent,
};
use crate::resize_trace::millis;

/// The resize trace stage that says, for each new width, where the buttons were placed and
/// whether the content's commit carried them.
pub const CAPTION_STAGE: &str = "app.caption";

/// The resize trace stage that says when the band was drawn again for a new width, against the
/// commit that placed the buttons there.
pub const CAPTION_DRAWN_STAGE: &str = "app.caption_drawn";

/// How a title bar image is laid out: its buttons in a slot at its left end, and the band
/// after it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptionPieces {
    /// The width of the slot at the image's left end that holds the buttons, right-aligned.
    pub slot: u32,
    /// The width of the buttons in it.
    pub buttons: u32,
    /// The width of the band after the slot: the window's width it was drawn for.
    pub band: u32,
    /// The image's height: the title bar's.
    pub height: u32,
}

impl CaptionPieces {
    /// The image's width and height.
    pub fn size(&self) -> (u32, u32) {
        (self.slot + self.band, self.height)
    }
}

/// A title bar drawn for a window to place in two pieces ([`place_caption`]).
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

/// The title bar laid out as `layout` as one image of two pieces: the buttons over the band's
/// fill, right-aligned in a `slot` at the image's left end (the slot is widened to the buttons
/// if narrower), then the band without its buttons, `layout.width` wide. Placed by
/// [`place_caption`], the two show exactly what
/// [`paint_title_bar`](super::caption::paint_title_bar) draws.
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
    };
    let (width, height) = pieces.size();
    let (width, height) = (width as usize, height as usize);
    let mut pixels = vec![0u8; width * height * 4];
    let strip = paint_buttons_on_band(layout, dpi, palette, state, content);
    let band = paint_band(layout, dpi, palette, state, content);
    let (slot, buttons, band_width) = (
        pieces.slot as usize,
        buttons as usize,
        layout.width as usize,
    );
    for y in 0..height {
        let row = y * width * 4;
        let left = row + (slot - buttons) * 4;
        pixels[left..left + buttons * 4]
            .copy_from_slice(&strip[y * buttons * 4..(y + 1) * buttons * 4]);
        let start = row + slot * 4;
        pixels[start..start + band_width * 4]
            .copy_from_slice(&band[y * band_width * 4..(y + 1) * band_width * 4]);
    }
    CaptionImage { pixels, pieces }
}

/// Where a window shows the two visuals of a title bar image laid out as `pieces`. Offsets are
/// window pixels from the client area's left edge; clips are the image's columns each visual
/// shows, before its offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptionPlacement {
    /// The window's width it is for.
    pub width: u32,
    /// The buttons' visual: the image's left edge, so the slot ends at the window's right edge.
    pub buttons_offset: i32,
    /// The columns of the image the buttons' visual shows: the slot.
    pub buttons_clip: (i32, i32),
    /// The band's visual: the image's left edge, a slot's width left of the window's, so the
    /// band starts at the window's left edge.
    pub band_offset: i32,
    /// The columns of the image the band's visual shows: from the slot to where the buttons
    /// begin in the window. A band drawn for a wider window is cut there, so its name never
    /// runs under the buttons; one drawn for a narrower window ends where it ends.
    pub band_clip: (i32, i32),
}

impl CaptionPlacement {
    /// Where the buttons end in the window: its right edge.
    pub fn buttons_right(&self) -> i32 {
        self.buttons_offset + self.buttons_clip.1
    }
}

/// Where a window `width` pixels wide shows the title bar image laid out as `pieces`. It
/// depends on the width, the slot and the buttons alone, so it can be committed with the
/// window's content before the band is drawn again at the new width.
pub fn place_caption(pieces: CaptionPieces, width: u32) -> CaptionPlacement {
    let slot = pieces.slot as i32;
    let width_px = width as i32;
    let buttons_left = width_px - pieces.buttons as i32;
    CaptionPlacement {
        width,
        buttons_offset: width_px - slot,
        buttons_clip: (0, slot),
        band_offset: -slot,
        band_clip: (slot, slot + buttons_left.max(0)),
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

    /// A title bar laid out as `pieces` was drawn for a window `width` pixels wide at `now`.
    /// Returns its placement, and how long after the content's commit at that width it came
    /// when the buttons were moved there before it was drawn.
    pub fn drawn(
        &mut self,
        pieces: CaptionPieces,
        width: u32,
        now: Instant,
    ) -> (CaptionPlacement, Option<Duration>) {
        self.pieces = Some(pieces);
        let placement = place_caption(pieces, width);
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

    /// The window's client area is `width` pixels wide now. Returns the placement the content's
    /// commit carries, or `None` when there is no title bar or it is already placed for that
    /// width.
    pub fn resized(&mut self, width: u32) -> Option<CaptionPlacement> {
        let pieces = self.pieces?;
        if self.placed.is_some_and(|placed| placed.width == width) {
            return None;
        }
        let placement = place_caption(pieces, width);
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
/// them, `placed=next_commit` when nothing else changed and the band's drawing commits them.
pub fn moved_detail(placement: CaptionPlacement, band: u32, committed: bool) -> String {
    let placed = if committed {
        "with_content"
    } else {
        "next_commit"
    };
    format!(
        "placed={placed} buttons_right={} window_width={} band_drawn_for={band}",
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

    /// What a compositor shows in the band of a window `width` pixels wide: the band's visual,
    /// then the buttons' visual over it, as `placement` places them, from `image`. A column no
    /// visual covers is transparent.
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
                    let top = pixel(column, y);
                    let at = (y * width + x as usize) * 4;
                    let alpha = f64::from(top[3]) / 255.0;
                    for channel in 0..4 {
                        let under = f64::from(out[at + channel]);
                        let mixed = f64::from(top[channel]) + under * (1.0 - alpha);
                        out[at + channel] = mixed.round().clamp(0.0, 255.0) as u8;
                    }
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

    #[test]
    fn fr22_the_two_pieces_show_the_whole_title_bar_at_every_width_and_scale() {
        // Placed for the width they were drawn at, the band and the buttons show exactly the
        // title bar drawn as one image: its look and its buttons do not change.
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
                        let placement = place_caption(image.pieces, width);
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
                follow.drawn(image.pieces, old, Instant::now());
                let placement = follow.resized(new).expect("a new width moves the buttons");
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

    /// A band of the app's colour with `title` and `icon` drawn for `layout`.
    fn content<'a>(layout: &CaptionLayout, title: &'a [u8], icon: &'a [u8]) -> TitleBarContent<'a> {
        TitleBarContent {
            fill: Some(0xFF30_3030),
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
        let (placement, _) = follow.drawn(first.pieces, width, Instant::now());
        let second = paint_caption_image(
            &new,
            192,
            &palette,
            &state,
            &content,
            buttons_slot(&new, 192, follow.slot()),
        );
        assert_eq!(second.pieces.slot, first.pieces.slot);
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
        let placement = place_caption(image.pieces, width);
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
    fn fr4_the_resize_trace_says_the_buttons_went_up_with_the_content() {
        let pieces = CaptionPieces {
            slot: 276,
            buttons: 138,
            band: 800,
            height: 32,
        };
        let mut follow = CaptionFollow::new();
        assert_eq!(follow.resized(800), None, "no title bar drawn yet");
        let start = Instant::now();
        let (placement, behind) = follow.drawn(pieces, 800, start);
        assert_eq!(placement.buttons_right(), 800);
        assert_eq!(behind, None);
        // The same width again places nothing new.
        assert_eq!(follow.resized(800), None);
        // A step of a drag: placed with the content's commit.
        let placement = follow.resized(812).expect("placed for the new width");
        assert_eq!(placement.buttons_offset, 812 - 276);
        let detail = follow.moved(placement, true, start);
        assert_eq!(
            detail,
            "placed=with_content buttons_right=812 window_width=812 band_drawn_for=800"
        );
        // The band is drawn at the new width after: how long after the content.
        let later = start + Duration::from_millis(9);
        let (_, behind) = follow.drawn(
            CaptionPieces {
                band: 812,
                ..pieces
            },
            812,
            later,
        );
        assert_eq!(behind, Some(Duration::from_millis(9)));
        assert_eq!(
            drawn_detail(812, Duration::from_millis(9)),
            "band_width=812 after_content_ms=9.0"
        );
        // A size whose commit had nothing else to show: the band's drawing commits the buttons.
        let placement = follow.resized(820).expect("placed");
        assert_eq!(
            follow.moved(placement, false, later),
            "placed=next_commit buttons_right=820 window_width=820 band_drawn_for=812"
        );
        follow.forget();
        assert_eq!(follow.resized(830), None);
    }
}
