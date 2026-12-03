//! The card a long press opens under a widget being edited, as a phone's home screen shows
//! one under a widget it picked up: a rounded card of frosted glass right below the widget
//! (above it when there is no room below), with a small pointer on its edge aimed at the
//! widget.
//!
//! Its top row has the name of the widget's app in the middle and a round info button at its
//! right, which opens the app's info. Under a divider, a slightly darker band holds the
//! widget's actions, each an outline icon over its label, spread evenly: Widget settings when
//! the widget can be set up again, Resize when it has more than one size, Create widget stack,
//! Edit stack for a widget in a stack, and Remove from home ([`card_actions_with_stack`]).
//! Choosing one does what the same item of the widget's menu does ([`super::menu`]); Resize
//! opens the sizes the menu offers, and Edit stack the changes to the stack.
//!
//! What is here is the same for every host: the card's parts, where it goes on the screen
//! ([`card_layout`]), what a point hits ([`CardLayout::hit`]), the order the keyboard moves
//! through them ([`CardLayout::parts`]), and its picture without its text ([`draw_card`]),
//! which the host writes over it in its own fonts. Its glass is the host's picture of the
//! screen under the card, blurred ([`super::paint::frosted`]); a host that has none, or
//! a user who turned transparency off, gets a solid card.

use super::geometry::{px_of_dip, Circle, ScreenRect};
use super::menu::{
    size_choices, MenuText, APP_INFO, CREATE_STACK, EDIT_STACK, REMOVE, RESIZE, SETTINGS,
};
use super::paint::{frosted, rounded_distance, Argb, Canvas, Image};
use crate::widgets::WidgetProvider;

/// The corner radius of the card: large, as a phone's.
pub const CARD_RADIUS_DIP: u32 = 24;

/// How far the card's pointer stands out of its edge.
pub const POINTER_DIP: u32 = 6;

/// How wide the card's pointer is where it leaves the card.
pub const POINTER_WIDTH_DIP: u32 = 12;

/// The room between the widget's frame and the tip of the card's pointer.
pub const CARD_GAP_DIP: u32 = 6;

/// The room around the card in its window: only for its pointer, which stands out of its top
/// or bottom edge, and the pixel its smoothed edge takes. The card casts no shadow.
pub const CARD_ROOM_DIP: u32 = POINTER_DIP + 2;

/// How close the card comes to the edges of the work area.
pub const SCREEN_MARGIN_DIP: u32 = 8;

/// The height of the card's top row, with the app's name and the info button.
pub const HEADER_DIP: u32 = 56;

/// The height of the band of actions.
pub const BAND_DIP: u32 = 72;

/// The diameter of the info button.
pub const INFO_DIP: u32 = 24;

/// The size of an action's icon.
pub const ICON_DIP: u32 = 24;

/// The size of the app's name.
pub const TITLE_TEXT_DIP: u32 = 16;

/// The size of an action's label.
pub const LABEL_TEXT_DIP: u32 = 13;

/// The narrowest an action's place in the band may be: its icon with room around it.
pub const CELL_MIN_DIP: u32 = 72;

/// The room on each side of an action's label within its place.
pub const CELL_PAD_DIP: u32 = 6;

/// The narrowest and the widest the card is made for its actions. It is only as wide as its
/// actions need between them, and wider than the widget's frame by at most
/// [`CARD_OVER_FRAME_DIP`] unless its actions need more.
pub const CARD_MIN_DIP: u32 = 220;
pub const CARD_MAX_DIP: u32 = 320;

/// How much wider than the widget's frame the card may be when its actions do not need it.
pub const CARD_OVER_FRAME_DIP: u32 = 60;

/// How far the glass blurs what is behind it.
pub const BLUR_DIP: u32 = 16;

/// How long the card takes to fade in once it opens.
pub const CARD_APPEAR: std::time::Duration = std::time::Duration::from_millis(150);

/// An action of the card's band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardAction {
    /// Open the widget's setup again.
    Settings,
    /// Choose among the sizes the widget allows.
    Resize,
    /// Take the widget off the desktop.
    Remove,
    /// Open the widget picker for a widget that joins this widget's stack.
    CreateStack,
    /// Choose among the changes to the widget's stack.
    EditStack,
}

impl CardAction {
    /// The command of the widget's menu that does the same ([`super::menu::choice_of`]).
    /// Resize is the menu's item that opens the sizes.
    pub fn command(self) -> u32 {
        match self {
            CardAction::Settings => SETTINGS,
            CardAction::Resize => RESIZE,
            CardAction::Remove => REMOVE,
            CardAction::CreateStack => CREATE_STACK,
            CardAction::EditStack => EDIT_STACK,
        }
    }

    /// Its label, under its icon.
    pub fn label(self, text: &MenuText) -> &'static str {
        match self {
            CardAction::Settings => text.settings,
            CardAction::Resize => text.resize,
            CardAction::Remove => text.remove_from_home,
            CardAction::CreateStack => text.create_stack,
            CardAction::EditStack => text.edit_stack,
        }
    }
}

/// The actions the card offers for `provider` with widget stacks, in order: those of
/// [`card_actions`], with Create widget stack before Remove from home, and Edit stack after it
/// for a widget in a stack (`stacked`).
pub fn card_actions_with_stack(provider: &WidgetProvider, stacked: bool) -> Vec<CardAction> {
    let mut out = card_actions(provider);
    let at = out.len().saturating_sub(1);
    out.insert(at, CardAction::CreateStack);
    if stacked {
        out.insert(at + 1, CardAction::EditStack);
    }
    out
}

/// The actions the card offers for `provider`, in order: Widget settings when the widget can
/// be set up again, Resize when it has more than one size, and Remove from home.
pub fn card_actions(provider: &WidgetProvider) -> Vec<CardAction> {
    let mut out = Vec::with_capacity(3);
    if provider.reconfigurable {
        out.push(CardAction::Settings);
    }
    if size_choices(provider).len() > 1 {
        out.push(CardAction::Resize);
    }
    out.push(CardAction::Remove);
    out
}

/// The name at the top of the card: the widget's app, as its provider names it; the widget's
/// own name when the app's is not known, and "Widget" when neither is.
pub fn card_title(text: &MenuText, provider: &WidgetProvider) -> String {
    [&provider.app_label, &provider.label]
        .into_iter()
        .map(|name| name.trim())
        .find(|name| !name.is_empty())
        .unwrap_or(text.widget)
        .to_string()
}

/// A part of the card the pointer or the keyboard can be on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardPart {
    /// The info button.
    Info,
    /// The action in this place of the band.
    Action(usize),
}

/// A rectangle in the card's window: left, top, width and height, in pixels.
pub type Rect = (i32, i32, i32, i32);

/// One action's place in the band.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub action: CardAction,
    /// The whole place, which a press anywhere in chooses the action.
    pub slot: Rect,
    /// Where its icon goes.
    pub icon: Rect,
    /// Where its label goes, its text centred in it.
    pub label: Rect,
}

/// The card's pointer: a triangle from its base on the card's edge to its tip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pointer {
    pub tip: (f32, f32),
    /// The line of the card's edge it stands on.
    pub base_y: f32,
    /// Half its width at its base.
    pub half: f32,
}

/// Where the card and its parts are, in its window's pixels on a monitor of `dpi`.
#[derive(Debug, Clone, PartialEq)]
pub struct CardLayout {
    pub dpi: u32,
    /// The card's window on the screen: left, top, right and bottom.
    pub window: ScreenRect,
    /// The card itself, without the room around it.
    pub body: Rect,
    pub radius: f32,
    pub pointer: Pointer,
    /// Whether the card is below the widget (its pointer on its top edge) or above it.
    pub below: bool,
    /// Where the app's name goes, centred.
    pub title: Rect,
    pub info: Circle,
    /// The row of the divider between the top row and the band.
    pub divider: i32,
    pub band: Rect,
    pub cells: Vec<Cell>,
}

/// What each action's place in the band needs, in pixels on a monitor of `dpi`, when its
/// label is `label_width` pixels wide in the host's font at [`LABEL_TEXT_DIP`]: the label with
/// [`CELL_PAD_DIP`] on each side, and [`CELL_MIN_DIP`] at least.
pub fn cell_need(label_width: i32, dpi: u32) -> i32 {
    (label_width.max(0) + 2 * px_of_dip(CELL_PAD_DIP, dpi)).max(px_of_dip(CELL_MIN_DIP, dpi))
}

/// How wide the card is, in pixels on a monitor of `dpi`, for a widget whose frame is
/// `frame_width` pixels wide, when its actions need `need` pixels together: only as wide as
/// they need, kept between [`CARD_MIN_DIP`] and [`CARD_MAX_DIP`], and never wider than the
/// frame plus [`CARD_OVER_FRAME_DIP`]; but never narrower than its actions need.
pub fn card_width(need: i32, frame_width: i32, dpi: u32) -> i32 {
    let px = |dip: u32| px_of_dip(dip, dpi);
    need.clamp(px(CARD_MIN_DIP), px(CARD_MAX_DIP))
        .min(frame_width + px(CARD_OVER_FRAME_DIP))
        .max(need)
}

/// Where the card goes for a widget shown at `target` on the screen (left, top, right and
/// bottom: the outer edge of the widget's frame) on a work area `area` of a monitor of `dpi`,
/// with `actions` in its band, their labels `label_widths` pixels wide in the host's font (a
/// label not given counts as empty). It is as wide as [`card_width`] makes it, centred under
/// the widget and kept on the work area. It goes below the widget when it fits there, else
/// above it when it fits there, else on the side with more room. Its pointer aims at the
/// widget's middle, kept clear of the card's rounded corners.
pub fn card_layout(
    target: ScreenRect,
    area: ScreenRect,
    dpi: u32,
    actions: &[CardAction],
    label_widths: &[i32],
) -> CardLayout {
    let px = |dip: u32| px_of_dip(dip, dpi);
    let margin = px(SCREEN_MARGIN_DIP);
    let room = px(CARD_ROOM_DIP);
    let reach = px(CARD_GAP_DIP) + px(POINTER_DIP);
    let count = actions.len().max(1) as i32;
    let needs: Vec<i32> = (0..actions.len())
        .map(|index| cell_need(label_widths.get(index).copied().unwrap_or(0), dpi))
        .collect();
    let need = needs.iter().sum::<i32>().max(px(CELL_MIN_DIP));
    let width =
        card_width(need, target.2 - target.0, dpi).min((area.2 - area.0 - 2 * margin).max(1));
    let (header, band) = (px(HEADER_DIP), px(BAND_DIP));
    let height = header + band;
    let below_top = target.3 + reach;
    let above_bottom = target.1 - reach;
    let fits_below = below_top + height + margin <= area.3;
    let fits_above = above_bottom - height - margin >= area.1;
    let below = fits_below || (!fits_above && area.3 - target.3 >= target.1 - area.1);
    let top = if below {
        below_top
    } else {
        above_bottom - height
    };
    let top = top.clamp(
        area.1 + margin,
        (area.3 - margin - height).max(area.1 + margin),
    );
    let middle = (target.0 + target.2) / 2;
    let left = (middle - width / 2).clamp(
        area.0 + margin,
        (area.2 - margin - width).max(area.0 + margin),
    );
    let window = (
        left - room,
        top - room,
        left + width + room,
        top + height + room,
    );
    let body = (room, room, width, height);
    let radius = px(CARD_RADIUS_DIP) as f32;
    let half = px(POINTER_WIDTH_DIP) as f32 / 2.0;
    let rise = px(POINTER_DIP) as f32;
    let first = room as f32 + radius + half;
    let last = ((room + width) as f32 - radius - half).max(first);
    let tip_x = ((middle - window.0) as f32).clamp(first, last);
    let pointer = if below {
        Pointer {
            tip: (tip_x, room as f32 - rise),
            base_y: room as f32,
            half,
        }
    } else {
        Pointer {
            tip: (tip_x, (room + height) as f32 + rise),
            base_y: (room + height) as f32,
            half,
        }
    };
    let info_d = px(INFO_DIP);
    let side = px(16);
    let info = Circle {
        cx: (room + width - side) as f32 - info_d as f32 / 2.0,
        cy: room as f32 + header as f32 / 2.0,
        radius: info_d as f32 / 2.0,
    };
    // The name keeps the same room on both sides, so it stays in the card's middle.
    let aside = side + info_d + px(6);
    let title = (room + aside, room, (width - 2 * aside).max(1), header);
    let band_rect = (room, room + header, width, band);
    // Each place gets what its label needs and an even share of the room left, so the
    // actions spread evenly across the band.
    let spare = (width - needs.iter().sum::<i32>()).max(0);
    let icon = px(ICON_DIP);
    let icon_top = band_rect.1 + px(12);
    let label_h = px(18);
    let label_top = icon_top + icon + px(4);
    let mut x = room;
    let cells = actions
        .iter()
        .enumerate()
        .map(|(index, &action)| {
            let i = index as i32;
            let share = spare * (i + 1) / count - spare * i / count;
            // The last place takes what the division left over.
            let w = if i == count - 1 {
                (room + width - x).max(1)
            } else {
                needs[index] + share
            };
            let cell = Cell {
                action,
                slot: (x, band_rect.1, w, band),
                icon: (x + (w - icon) / 2, icon_top, icon, icon),
                label: (x + px(2), label_top, (w - px(4)).max(1), label_h),
            };
            x += w;
            cell
        })
        .collect();
    CardLayout {
        dpi,
        window,
        body,
        radius,
        pointer,
        below,
        title,
        info,
        divider: room + header,
        band: band_rect,
        cells,
    }
}

/// How much of the pixel centred at `x`, `y` a triangle covers, from 0 to 1, sampled four by
/// four.
fn triangle_coverage(points: [(f32, f32); 3], x: f32, y: f32) -> f32 {
    let side = |a: (f32, f32), b: (f32, f32), p: (f32, f32)| {
        (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)
    };
    let [a, b, c] = points;
    let mut inside = 0;
    for sy in 0..4 {
        for sx in 0..4 {
            let p = (
                x - 0.5 + (sx as f32 + 0.5) / 4.0,
                y - 0.5 + (sy as f32 + 0.5) / 4.0,
            );
            let (d1, d2, d3) = (side(a, b, p), side(b, c, p), side(c, a, p));
            let negative = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
            let positive = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
            if !(negative && positive) {
                inside += 1;
            }
        }
    }
    inside as f32 / 16.0
}

impl CardLayout {
    /// The card's window's size in pixels.
    pub fn size(&self) -> (i32, i32) {
        (
            (self.window.2 - self.window.0).max(1),
            (self.window.3 - self.window.1).max(1),
        )
    }

    /// The pointer's three corners: its tip and the two ends of its base, its base a pixel
    /// into the card so no seam shows between them.
    fn pointer_points(&self) -> [(f32, f32); 3] {
        let p = self.pointer;
        let into = if self.below { 1.0 } else { -1.0 };
        [
            p.tip,
            (p.tip.0 - p.half, p.base_y + into),
            (p.tip.0 + p.half, p.base_y + into),
        ]
    }

    /// How much of the pixel centred at `x`, `y` the card covers, its pointer with it.
    pub fn coverage(&self, x: f32, y: f32) -> f32 {
        let (bx, by, bw, bh) = self.body;
        let d = rounded_distance(
            x,
            y,
            bx as f32,
            by as f32,
            bw as f32,
            bh as f32,
            self.radius,
        );
        let body = (0.5 - d).clamp(0.0, 1.0);
        let p = self.pointer;
        let (low, high) = if p.tip.1 < p.base_y {
            (p.tip.1 - 1.0, p.base_y + 1.0)
        } else {
            (p.base_y - 1.0, p.tip.1 + 1.0)
        };
        let near = (x - p.tip.0).abs() <= p.half + 1.0 && y >= low && y <= high;
        let tip = if near {
            triangle_coverage(self.pointer_points(), x, y)
        } else {
            0.0
        };
        body.max(tip)
    }

    /// Whether the point `x`, `y` (in the card's window) is on the card or its pointer.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.coverage(x as f32 + 0.5, y as f32 + 0.5) >= 0.5
    }

    /// The part of the card at `x`, `y` in its window, if any.
    pub fn hit(&self, x: i32, y: i32) -> Option<CardPart> {
        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
        // The info button takes a press a little around it too.
        let reach = Circle {
            radius: self.info.radius + px_of_dip(4, self.dpi) as f32,
            ..self.info
        };
        if reach.contains(px, py) {
            return Some(CardPart::Info);
        }
        if !self.contains(x, y) {
            return None;
        }
        self.cells
            .iter()
            .position(|cell| {
                let (cx, cy, cw, ch) = cell.slot;
                x >= cx && x < cx + cw && y >= cy && y < cy + ch
            })
            .map(CardPart::Action)
    }

    /// The parts in the order the keyboard moves through them: the actions from left to
    /// right, then the info button, as they read.
    pub fn parts(&self) -> Vec<CardPart> {
        let mut out: Vec<CardPart> = (0..self.cells.len()).map(CardPart::Action).collect();
        out.push(CardPart::Info);
        out
    }

    /// The part after `from` (`forward`) or before it, going round; the first or the last
    /// part when the keyboard is on none.
    pub fn next(&self, from: Option<CardPart>, forward: bool) -> CardPart {
        let parts = self.parts();
        let count = parts.len();
        let at = from.and_then(|part| parts.iter().position(|p| *p == part));
        let index = match (at, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
        };
        parts[index]
    }

    /// Where a part is in the card's window.
    pub fn bounds_of(&self, part: CardPart) -> Rect {
        match part {
            CardPart::Info => {
                let r = self.info.radius;
                (
                    (self.info.cx - r).floor() as i32,
                    (self.info.cy - r).floor() as i32,
                    (2.0 * r).ceil() as i32,
                    (2.0 * r).ceil() as i32,
                )
            }
            CardPart::Action(index) => self.cells.get(index).map_or((0, 0, 0, 0), |c| c.slot),
        }
    }

    /// What choosing a part does, as a command of the widget's menu: [`APP_INFO`] for the info
    /// button, and the action's own command for an action.
    pub fn command_of(&self, part: CardPart) -> Option<u32> {
        match part {
            CardPart::Info => Some(APP_INFO),
            CardPart::Action(index) => self.cells.get(index).map(|cell| cell.action.command()),
        }
    }
}

/// The colors of the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardLook {
    /// What the glass is tinted with over the blur of what is behind it; an opaque color for
    /// a solid card.
    pub tint: Argb,
    /// What darkens the band of actions a little more.
    pub band: Argb,
    pub divider: Argb,
    /// The app's name, the labels and the icons.
    pub text: Argb,
    /// Behind the part the pointer is on, and behind the one being pressed.
    pub hover: Argb,
    pub pressed: Argb,
    /// The ring around the part the keyboard is on: the desktop's accent.
    pub focus: Argb,
}

impl CardLook {
    /// The card on a dark or a light desktop with `accent`, of frosted glass when `glass`
    /// (a picture of what is behind it is drawn under the tint), else solid.
    pub fn new(dark: bool, accent: Argb, glass: bool) -> CardLook {
        let tint = |argb: Argb| {
            if glass {
                argb
            } else {
                argb | 0xFF00_0000
            }
        };
        if dark {
            CardLook {
                tint: tint(0xB824_2424),
                band: 0x1A00_0000,
                divider: 0x24FF_FFFF,
                text: 0xFFFF_FFFF,
                hover: 0x14FF_FFFF,
                pressed: 0x0AFF_FFFF,
                focus: accent | 0xFF00_0000,
            }
        } else {
            CardLook {
                tint: tint(0xB8F7_F7F7),
                band: 0x0F00_0000,
                divider: 0x1A00_0000,
                text: 0xE600_0000,
                hover: 0x0F00_0000,
                pressed: 0x1A00_0000,
                focus: accent | 0xFF00_0000,
            }
        }
    }

    /// The card under a high contrast theme: solid in the theme's `window` color, its text
    /// and divider in `text`, and what the pointer or the keyboard is on in `highlight`.
    pub fn contrast(window: Argb, text: Argb, highlight: Argb) -> CardLook {
        let solid = |argb: Argb| argb | 0xFF00_0000;
        CardLook {
            tint: solid(window),
            band: 0,
            divider: solid(text),
            text: solid(text),
            hover: solid(highlight),
            pressed: solid(highlight),
            focus: solid(highlight),
        }
    }

    /// Whether the card shows what is behind it through its glass.
    pub fn glass(&self) -> bool {
        self.tint >> 24 != 0xFF
    }
}

/// How the parts of the card are being used, which the picture shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CardState {
    /// The part the pointer is over.
    pub hover: Option<CardPart>,
    /// The part being pressed.
    pub pressed: Option<CardPart>,
    /// The part the keyboard is on, ringed in the accent.
    pub focus: Option<CardPart>,
}

/// Lays premultiplied BGRA `over` on the pixel `under`, scaled by `coverage`.
fn over(under: &mut [u8], over: [f32; 4], coverage: f32) {
    let alpha = over[3] / 255.0 * coverage;
    let keep = 1.0 - alpha;
    for (channel, value) in under.iter_mut().zip(over) {
        *channel = (f32::from(*channel) * keep + value * coverage)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}

/// The picture of the card laid out as `layout`, without its text and icons, which the host
/// writes over it: its glass (`behind`, the host's picture of the screen under the card's
/// window, blurred and tinted; or the tint alone, solid, without one), its band and divider,
/// and the highlights and the keyboard's ring that `state` asks for. It casts no shadow:
/// nothing is drawn outside the card and its pointer. Premultiplied BGRA rows of the window's
/// size.
pub fn draw_card(
    layout: &CardLayout,
    behind: Option<&Image>,
    look: &CardLook,
    state: CardState,
) -> Vec<u8> {
    let (width, height) = layout.size();
    let (w, h) = (width as usize, height as usize);
    let mut pixels = vec![0u8; w * h * 4];
    let dpi = layout.dpi;
    let (bx, _, bw, _) = layout.body;
    let (bx, bw) = (bx as f32, bw as f32);
    // The glass: what is behind, blurred, under the tint; opaque, so nothing under it ever
    // shows through.
    let blurred = match behind {
        Some(image) if look.glass() && image.width as usize == w && image.height as usize == h => {
            Some(frosted(image, px_of_dip(BLUR_DIP, dpi).max(1) as usize / 3))
        }
        _ => None,
    };
    let straight = |argb: Argb| {
        let a = (argb >> 24) as f32;
        let c = |shift: u32| ((argb >> shift) & 0xff) as f32 * a / 255.0;
        [c(0), c(8), c(16), a]
    };
    let tint = straight(look.tint);
    let band = straight(look.band);
    let (band_x, band_y, band_w, band_h) = layout.band;
    let band_bottom = band_y + band_h;
    for y in 0..h {
        for x in 0..w {
            let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
            let cover = layout.coverage(cx, cy);
            if cover <= 0.0 {
                continue;
            }
            let at = (y * w + x) * 4;
            // The glass's own color at this pixel: the blur behind, made opaque, the tint
            // over it.
            let mut glass = match &blurred {
                Some(image) => {
                    let p = &image.pixels[at..at + 4];
                    [f32::from(p[0]), f32::from(p[1]), f32::from(p[2]), 255.0]
                }
                None => [0.0, 0.0, 0.0, 255.0],
            };
            let blend = |base: &mut [f32; 4], top: [f32; 4]| {
                let keep = 1.0 - top[3] / 255.0;
                for i in 0..3 {
                    base[i] = base[i] * keep + top[i];
                }
            };
            blend(&mut glass, tint);
            let (xi, yi) = (x as i32, y as i32);
            let in_band = xi >= band_x && xi < band_x + band_w && yi >= band_y;
            // The band reaches the card's bottom, its rounded corners with it, or its pointer
            // when the card is above the widget.
            if in_band && (yi < band_bottom || !layout.below) {
                blend(&mut glass, band);
            }
            over(&mut pixels[at..at + 4], glass, cover);
        }
    }
    let mut canvas = Canvas {
        width: w,
        height: h,
        pixels: &mut pixels,
    };
    // The divider, across the card.
    if look.divider >> 24 != 0 {
        let thick = px_of_dip(1, dpi).max(1) as f32;
        canvas.fill_rounded(bx, layout.divider as f32, bw, thick, 0.0, look.divider);
    }
    // The highlights behind the part the pointer is on or presses.
    let highlight = |canvas: &mut Canvas<'_>, part: CardPart, color: Argb| {
        if color >> 24 == 0 {
            return;
        }
        match part {
            CardPart::Info => {
                let r = layout.info.radius;
                canvas.fill_rounded(
                    layout.info.cx - r,
                    layout.info.cy - r,
                    2.0 * r,
                    2.0 * r,
                    r,
                    color,
                );
            }
            CardPart::Action(index) => {
                if let Some(cell) = layout.cells.get(index) {
                    let inset = px_of_dip(6, dpi) as f32;
                    let (x, y, cw, ch) = cell.slot;
                    canvas.fill_rounded(
                        x as f32 + inset,
                        y as f32 + inset,
                        cw as f32 - 2.0 * inset,
                        ch as f32 - 2.0 * inset,
                        px_of_dip(12, dpi) as f32,
                        color,
                    );
                }
            }
        }
    };
    if let Some(part) = state.hover.filter(|part| Some(*part) != state.pressed) {
        highlight(&mut canvas, part, look.hover);
    }
    if let Some(part) = state.pressed {
        highlight(&mut canvas, part, look.pressed);
    }
    // The keyboard's ring.
    if let Some(part) = state.focus {
        let ring = px_of_dip(2, dpi).max(1) as f32;
        match part {
            CardPart::Info => {
                let r = layout.info.radius + ring;
                canvas.stroke_rounded(
                    (layout.info.cx - r, layout.info.cy - r, 2.0 * r, 2.0 * r),
                    r,
                    ring,
                    look.focus,
                );
            }
            CardPart::Action(index) => {
                if let Some(cell) = layout.cells.get(index) {
                    let inset = px_of_dip(4, dpi) as f32;
                    let (x, y, cw, ch) = cell.slot;
                    canvas.stroke_rounded(
                        (
                            x as f32 + inset,
                            y as f32 + inset,
                            cw as f32 - 2.0 * inset,
                            ch as f32 - 2.0 * inset,
                        ),
                        px_of_dip(14, dpi) as f32,
                        ring,
                        look.focus,
                    );
                }
            }
        }
    }
    pixels
}

/// How far the card has faded in at `elapsed` since it opened, from 0 to 1, easing out.
pub fn card_appear(elapsed: std::time::Duration) -> f32 {
    let t = (elapsed.as_secs_f32() / CARD_APPEAR.as_secs_f32()).clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_language::UiLanguage;
    use crate::widget_windows::menu::{choice_of, menu_text, MenuChoice};

    fn clock() -> WidgetProvider {
        WidgetProvider {
            provider: "com.example.clock/.ClockWidget".into(),
            package_name: "com.example.clock".into(),
            label: "Clock".into(),
            app_label: "Material You Widgets".into(),
            min_width_dp: 110,
            min_height_dp: 40,
            default_width_dp: 180,
            default_height_dp: 110,
            resize_mode: 3,
            ..WidgetProvider::default()
        }
    }

    const AREA: ScreenRect = (0, 0, 1920, 1040);

    /// The card offers Create widget stack before Remove from home for every widget, and Edit
    /// stack for one in a stack, each doing what the same item of the menu does.
    #[test]
    fn fr12_the_widget_card_offers_create_widget_stack_and_edit_stack() {
        assert_eq!(
            card_actions_with_stack(&clock(), false),
            [
                CardAction::Resize,
                CardAction::CreateStack,
                CardAction::Remove
            ]
        );
        assert_eq!(
            card_actions_with_stack(&clock(), true),
            [
                CardAction::Resize,
                CardAction::CreateStack,
                CardAction::EditStack,
                CardAction::Remove
            ]
        );
        let korean = menu_text(UiLanguage::Korean);
        let english = menu_text(UiLanguage::English);
        assert_eq!(CardAction::CreateStack.label(&korean), "위젯 스택 만들기");
        assert_eq!(
            CardAction::CreateStack.label(&english),
            "Create widget stack"
        );
        assert_eq!(CardAction::EditStack.label(&korean), "스택 편집");
        let sizes = size_choices(&clock());
        assert_eq!(
            choice_of(CardAction::CreateStack.command(), &sizes),
            Some(MenuChoice::CreateStack)
        );
        // Edit stack opens the stack's changes, as Resize opens the sizes.
        assert_eq!(choice_of(CardAction::EditStack.command(), &sizes), None);
        // Four actions still fit the card's widest.
        let layout = card_layout(
            (100, 100, 300, 200),
            AREA,
            96,
            &card_actions_with_stack(&clock(), true),
            &[],
        );
        assert_eq!(layout.cells.len(), 4);
    }

    /// The card offers Widget settings only for a widget that can be set up again, Resize
    /// only for one with more than one size, and always Remove from home, labelled as a
    /// phone's home screen labels it, in English and in Korean. These are the actions without
    /// widget stacks ([`card_actions_with_stack`] adds those).
    #[test]
    fn fr12_the_widget_card_offers_the_widgets_actions_and_no_stack() {
        assert_eq!(
            card_actions(&clock()),
            [CardAction::Resize, CardAction::Remove]
        );
        let settable = WidgetProvider {
            reconfigurable: true,
            ..clock()
        };
        assert_eq!(
            card_actions(&settable),
            [CardAction::Settings, CardAction::Resize, CardAction::Remove]
        );
        let fixed = WidgetProvider {
            resize_mode: 0,
            ..clock()
        };
        assert_eq!(card_actions(&fixed), [CardAction::Remove]);
        let english = menu_text(UiLanguage::English);
        let korean = menu_text(UiLanguage::Korean);
        assert_eq!(CardAction::Remove.label(&english), "Remove from home");
        assert_eq!(CardAction::Remove.label(&korean), "홈에서 삭제");
        assert_eq!(CardAction::Settings.label(&korean), "위젯 설정");
        // Each action does what the same item of the widget's menu does.
        let sizes = size_choices(&clock());
        assert_eq!(
            choice_of(CardAction::Remove.command(), &sizes),
            Some(MenuChoice::Remove)
        );
        assert_eq!(
            choice_of(CardAction::Settings.command(), &sizes),
            Some(MenuChoice::Settings)
        );
        assert_eq!(CardAction::Resize.command(), RESIZE);
    }

    /// The card's name is the widget's app, else the widget's own name, else "Widget".
    #[test]
    fn fr12_the_widget_card_is_named_after_the_widgets_app() {
        let text = menu_text(UiLanguage::English);
        assert_eq!(card_title(&text, &clock()), "Material You Widgets");
        let unnamed_app = WidgetProvider {
            app_label: " ".into(),
            ..clock()
        };
        assert_eq!(card_title(&text, &unnamed_app), "Clock");
        assert_eq!(card_title(&text, &WidgetProvider::default()), "Widget");
    }

    /// The card goes right below the widget with its pointer on its top edge aimed at the
    /// widget's middle, at 100 % and at 200 %; near the bottom of the screen it goes above
    /// with its pointer on its bottom edge; it stays on the work area.
    #[test]
    fn fr12_the_widget_card_goes_below_the_widget_or_above_it_near_the_bottom() {
        let actions = card_actions(&clock());
        for dpi in [96, 192] {
            let px = |dip: u32| px_of_dip(dip, dpi);
            let widget = (300, 200, 300 + px(200), 200 + px(120));
            let card = card_layout(widget, AREA, dpi, &actions, &[]);
            assert!(card.below);
            let (bx, by, bw, _) = card.body;
            let body_top = card.window.1 + by;
            assert_eq!(body_top, widget.3 + px(CARD_GAP_DIP) + px(POINTER_DIP));
            // Aimed at the widget's middle, its tip above the card.
            let tip_x = card.window.0 as f32 + card.pointer.tip.0;
            assert!((tip_x - (widget.0 + widget.2) as f32 / 2.0).abs() <= 1.0);
            assert!(card.pointer.tip.1 < by as f32);
            // Only as wide as its actions need: the narrowest card.
            assert_eq!(bw, px(CARD_MIN_DIP));
            assert!(card.window.0 + bx >= AREA.0);

            let low = (300, AREA.3 - px(130), 300 + px(200), AREA.3 - px(10));
            let card = card_layout(low, AREA, dpi, &actions, &[]);
            assert!(!card.below, "no room below: above");
            let (_, by, _, bh) = card.body;
            assert_eq!(
                card.window.1 + by + bh,
                low.1 - px(CARD_GAP_DIP) - px(POINTER_DIP)
            );
            assert!(card.pointer.tip.1 > (by + bh) as f32);
        }
        // A widget at the screen's right edge keeps its card on the work area, and the
        // pointer clear of the card's corners.
        let edge = (1800, 300, 1920, 400);
        let card = card_layout(edge, AREA, 96, &actions, &[]);
        let (bx, _, bw, _) = card.body;
        assert!(card.window.0 + bx + bw <= AREA.2 - px_of_dip(SCREEN_MARGIN_DIP, 96));
        assert!(card.pointer.tip.0 <= (bx + bw) as f32 - card.radius);
    }

    /// A press on the info button chooses it; one on an action's place chooses that action;
    /// the keyboard goes through the actions and then the info button, round again.
    #[test]
    fn fr12_the_widget_card_parts_are_hit_and_reached_by_the_keyboard() {
        let settable = WidgetProvider {
            reconfigurable: true,
            ..clock()
        };
        let actions = card_actions(&settable);
        let card = card_layout((300, 200, 600, 400), AREA, 96, &actions, &[]);
        let info = (card.info.cx as i32, card.info.cy as i32);
        assert_eq!(card.hit(info.0, info.1), Some(CardPart::Info));
        assert_eq!(card.command_of(CardPart::Info), Some(APP_INFO));
        for (index, cell) in card.cells.iter().enumerate() {
            let (x, y, w, h) = cell.slot;
            assert_eq!(
                card.hit(x + w / 2, y + h / 2),
                Some(CardPart::Action(index))
            );
            assert_eq!(
                card.command_of(CardPart::Action(index)),
                Some(cell.action.command())
            );
        }
        // The middle of the top row, on the app's name, chooses nothing; nor does the room
        // around the card.
        let (tx, ty, tw, th) = card.title;
        assert_eq!(card.hit(tx + tw / 2, ty + th / 2), None);
        assert_eq!(card.hit(0, 0), None);
        // The pointer is part of the card.
        let tip = card.pointer.tip;
        assert!(card.contains(tip.0 as i32, tip.1 as i32 + 3));
        assert_eq!(card.next(None, true), CardPart::Action(0));
        assert_eq!(card.next(Some(CardPart::Action(2)), true), CardPart::Info);
        assert_eq!(card.next(Some(CardPart::Info), true), CardPart::Action(0));
        assert_eq!(card.next(Some(CardPart::Action(0)), false), CardPart::Info);
    }

    /// The card's glass shows what is behind it, blurred and tinted, in its band a little
    /// darker than its top row; a card without glass is solid; the room around it is clear,
    /// with no shadow, and its corners are rounded.
    #[test]
    fn fr12_the_widget_card_is_frosted_glass_with_a_darker_band() {
        let actions = card_actions(&clock());
        let card = card_layout((300, 200, 600, 400), AREA, 96, &actions, &[]);
        let (w, h) = card.size();
        let (w, h) = (w as usize, h as usize);
        // Behind the card: a red left half and a blue right half.
        let mut behind = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let at = (y * w + x) * 4;
                let color = if x < w / 2 {
                    [0, 0, 255, 255]
                } else {
                    [255, 0, 0, 255]
                };
                behind[at..at + 4].copy_from_slice(&color);
            }
        }
        let behind = Image {
            width: w as u32,
            height: h as u32,
            pixels: behind,
        };
        for dark in [false, true] {
            let look = CardLook::new(dark, 0xFF00_78D4, true);
            let pixels = draw_card(&card, Some(&behind), &look, CardState::default());
            let at = |x: i32, y: i32| {
                let i = (y as usize * w + x as usize) * 4;
                [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
            };
            let (bx, by, bw, bh) = card.body;
            let (_, band_y, _, _) = card.band;
            // Opaque on the card; the red behind its left shows through, tinted.
            let left = at(bx + 30, by + 10);
            assert_eq!(left[3], 255);
            assert!(left[2] > left[0], "the red behind shows: {left:?}");
            let right = at(bx + bw - 30, by + 10);
            assert!(right[0] > right[2], "the blue behind shows: {right:?}");
            // The band is darker than the top row, at the same place across.
            let top_row = at(bx + bw / 2, by + 10);
            let band = at(bx + bw / 2, band_y + 10);
            let sum = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
            assert!(sum(band) < sum(top_row), "{band:?} {top_row:?}");
            // The very corner of the card is outside its rounding.
            assert!(at(bx, by)[3] < 255);
            assert!(at(bx + bw - 1, by + bh - 1)[3] < 255);
            // The window's corner is clear.
            assert_eq!(at(0, 0)[3], 0);
        }
        let solid = CardLook::new(false, 0xFF00_78D4, false);
        assert!(!solid.glass());
        let pixels = draw_card(&card, Some(&behind), &solid, CardState::default());
        let (bx, by, _, _) = card.body;
        let i = ((by + 10) as usize * w + (bx + 30) as usize) * 4;
        assert_eq!(pixels[i], pixels[i + 2], "no red behind a solid card");
    }

    /// The card fades in over a moment, quickly at first.
    #[test]
    fn fr12_the_widget_card_fades_in() {
        use std::time::Duration;
        assert_eq!(card_appear(Duration::ZERO), 0.0);
        assert!(card_appear(CARD_APPEAR / 2) > 0.5);
        assert_eq!(card_appear(CARD_APPEAR), 1.0);
        assert_eq!(card_appear(Duration::from_secs(1)), 1.0);
    }

    /// The card is compact, sized as a phone's: a title row 56 dp high and a band 72 dp high,
    /// 24 dp corners, a 24 dp info button and icons, a pointer 12 dp wide and 6 dp high, and
    /// only as wide as its actions need between 220 and 320 dp, at 100 % and at 200 %.
    #[test]
    fn fr12_the_widget_card_is_compact_like_a_phones() {
        let actions = [
            CardAction::Resize,
            CardAction::CreateStack,
            CardAction::Remove,
        ];
        for (dpi, scale) in [(96, 1), (192, 2)] {
            let px = |dip: i32| dip * scale;
            // A widget whose frame is 214 dp wide, as in a phone's picture of one, and labels
            // of 40, 100 and 100 dp in the host's font.
            let frame = (300, 200, 300 + px(214), 200 + px(160));
            let labels = [px(40), px(100), px(100)];
            let card = card_layout(frame, AREA, dpi, &actions, &labels);
            let (_, _, bw, bh) = card.body;
            // 72 + 112 + 112: what the three labels need with their room.
            assert_eq!(bw, px(296), "at {dpi} dpi");
            assert!(bw >= px(220) && bw <= px(320));
            assert_eq!(bh, px(128));
            assert_eq!(card.band.3, px(72));
            assert_eq!(card.band.1 - card.body.1, px(56));
            assert_eq!(card.radius, px(24) as f32);
            assert_eq!(card.info.radius, px(12) as f32);
            assert!(card.cells.iter().all(|c| c.icon.2 == px(24)));
            assert_eq!(card.pointer.half, px(6) as f32);
            assert_eq!(card.pointer.base_y - card.pointer.tip.1, px(6) as f32);
            // The window has room only for the pointer: 8 dp on each side, no shadow.
            let (w, h) = card.size();
            assert_eq!((w, h), (bw + px(16), bh + px(16)));
            // The places of the actions fill the band, evenly spread: none narrower than its
            // label needs.
            let total: i32 = card.cells.iter().map(|c| c.slot.2).sum();
            assert_eq!(total, bw);
            for (cell, label) in card.cells.iter().zip(labels) {
                assert!(cell.slot.2 >= label + px(12), "{cell:?}");
            }

            // Short labels under a wide widget: only as wide as the actions need, the narrowest
            // card, not as wide as the widget.
            let wide = (300, 200, 300 + px(600), 200 + px(160));
            let card = card_layout(wide, AREA, dpi, &actions, &[px(30); 3]);
            assert_eq!(card.body.2, px(220));
            // Long labels: as wide as they need, past 320 dp if it must be.
            let card = card_layout(frame, AREA, dpi, &actions, &[px(110); 3]);
            assert_eq!(card.body.2, px(366));
            // A small widget: no wider than its frame and 60 dp unless the actions need it.
            let small = (300, 200, 300 + px(120), 200 + px(80));
            let card = card_layout(small, AREA, dpi, &actions, &[px(30); 3]);
            assert_eq!(card.body.2, px(216));
            let card = card_layout(small, AREA, dpi, &actions[..2], &[px(30); 2]);
            assert_eq!(card.body.2, px(180));
        }
    }

    /// The card casts no shadow: on a light and a dark desktop, at 100 % and at 200 %, with
    /// glass or solid, nothing outside the card and its pointer is painted.
    #[test]
    fn fr12_the_widget_card_casts_no_shadow() {
        let actions = card_actions(&clock());
        for dpi in [96, 192] {
            let card = card_layout((300, 200, 600, 400), AREA, dpi, &actions, &[]);
            let (w, h) = card.size();
            for dark in [false, true] {
                for glass in [false, true] {
                    let look = CardLook::new(dark, 0xFF00_78D4, glass);
                    let pixels = draw_card(&card, None, &look, CardState::default());
                    for y in 0..h {
                        for x in 0..w {
                            let cover = card.coverage(x as f32 + 0.5, y as f32 + 0.5);
                            let alpha = pixels[(y as usize * w as usize + x as usize) * 4 + 3];
                            assert!(
                                cover > 0.0 || alpha == 0,
                                "{x},{y} at {dpi} dpi is painted outside the card: {alpha}"
                            );
                        }
                    }
                }
            }
        }
    }
}
