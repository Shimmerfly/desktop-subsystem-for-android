//! Widget stacks: several widgets in one place on the desktop, one of them shown at a time, as
//! a phone's home screen stacks them.
//!
//! A stack is the widgets whose placements name the same stack ([`StackSlot::id`]). They share
//! one place and one size, the size of the widget the stack was made from; a widget joins only
//! when it can take that size ([`fits`]). The stack shows one of them ([`StackSlot::shown`]),
//! and the others are hidden: they keep receiving what their apps draw, but no host draws them
//! ([`is_drawn`]), so a stack costs no more memory than the same widgets placed apart.
//!
//! Everything a stack does is a change to the placements the service keeps, worked out here
//! once for every host ([`arrange`]): joining a stack (from the edit menu's "Create widget
//! stack", or by dropping a widget on another), showing another of its widgets (the mouse
//! wheel, a horizontal swipe, the arrow keys: [`step`]), moving one to another place in it,
//! taking one out, which puts it on the desktop on its own, and breaking it up. A stack left
//! with one widget is a plain widget again ([`normalized`]). Moving or resizing the widget a
//! stack shows moves or resizes them all ([`follow`]), and a removed widget leaves its stack
//! as taking it out would ([`after_removal`]).
//!
//! Placements saved before stacks existed have no stack and load unchanged.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::widgets::{clamp_size, Placement, WidgetProvider};

/// A widget's place in a widget stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StackSlot {
    /// The stack: the same for each of its widgets, above 0.
    pub id: u32,
    /// The widget's place in the stack, from 0: the order its position dots show.
    pub order: u32,
    /// Whether the stack shows this widget.
    pub shown: bool,
}

/// How far, in the host's physical pixels, a widget taken out of a stack, or one of a stack
/// that breaks up, is set from the stack and from each other, right and down, so none hides
/// another.
pub const APART_STEP: i32 = 48;

/// A change to a widget's stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackChange {
    /// The widget joins the stack of `onto` (which becomes a stack when it is in none), takes
    /// its size and is the one it shows.
    Join { onto: i32 },
    /// The stack shows the widget.
    Show,
    /// The widget moves to place `to` in its stack, from 0.
    Move { to: u32 },
    /// The widget leaves its stack and is placed on the desktop on its own.
    TakeOut,
    /// The widget's stack breaks up: each of its widgets is placed on its own.
    Break,
}

/// Why a change to a stack was not made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackRefusal {
    /// There is no such widget placed.
    NoWidget(i32),
    /// A widget cannot join itself, or the stack it is in already.
    SameStack(i32),
    /// The widget cannot be the stack's size, `width_dp` by `height_dp`.
    Size {
        widget_id: i32,
        width_dp: u32,
        height_dp: u32,
    },
    /// The change needs a stack, and the widget is in none.
    NotStacked(i32),
}

impl std::fmt::Display for StackRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StackRefusal::NoWidget(id) => write!(f, "there is no widget {id}"),
            StackRefusal::SameStack(id) => {
                write!(f, "widget {id} is in that widget stack already")
            }
            StackRefusal::Size {
                widget_id,
                width_dp,
                height_dp,
            } => write!(
                f,
                "widget {widget_id} cannot be {width_dp} by {height_dp} dp, the size of the \
                 widget stack, so it was not added to it"
            ),
            StackRefusal::NotStacked(id) => write!(f, "widget {id} is in no widget stack"),
        }
    }
}

/// Whether a host draws the widget placed at `placement`: one in no stack always, one in a
/// stack only while the stack shows it.
pub fn is_drawn(placement: &Placement) -> bool {
    placement.stack.is_none_or(|slot| slot.shown)
}

/// Whether the widget of `provider` can be `width_dp` by `height_dp`, the size of a stack it
/// would join.
pub fn fits(provider: &WidgetProvider, width_dp: u32, height_dp: u32) -> bool {
    clamp_size(provider, width_dp, height_dp) == (width_dp, height_dp)
}

/// The widgets of stack `id`, in their order.
pub fn members(all: &BTreeMap<i32, Placement>, id: u32) -> Vec<i32> {
    let mut out: Vec<(u32, i32)> = all
        .iter()
        .filter_map(|(widget_id, p)| {
            p.stack
                .filter(|slot| slot.id == id)
                .map(|slot| (slot.order, *widget_id))
        })
        .collect();
    out.sort_unstable();
    out.into_iter().map(|(_, widget_id)| widget_id).collect()
}

/// What the position dots under the stack of `widget_id` show: how many widgets it has, and
/// the place of the one it shows. None for a widget in no stack.
pub fn dots(all: &BTreeMap<i32, Placement>, widget_id: i32) -> Option<(usize, usize)> {
    let slot = all.get(&widget_id)?.stack?;
    let members = members(all, slot.id);
    let shown = members
        .iter()
        .position(|id| all.get(id).and_then(|p| p.stack).is_some_and(|s| s.shown))?;
    Some((members.len(), shown))
}

/// The widget the stack of `widget_id` shows next: the one after it with `forward`, else the
/// one before it, coming round at either end. None for a widget in no stack, or one alone.
pub fn step(all: &BTreeMap<i32, Placement>, widget_id: i32, forward: bool) -> Option<i32> {
    let slot = all.get(&widget_id)?.stack?;
    let members = members(all, slot.id);
    if members.len() < 2 {
        return None;
    }
    let at = members.iter().position(|id| *id == widget_id)?;
    let next = if forward {
        (at + 1) % members.len()
    } else {
        (at + members.len() - 1) % members.len()
    };
    Some(members[next])
}

/// A stack ID no placement uses.
fn new_stack_id(all: &BTreeMap<i32, Placement>) -> u32 {
    all.values()
        .filter_map(|p| p.stack.map(|slot| slot.id))
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1)
}

/// `base` moved right and down by [`APART_STEP`] until no other widget in `all` (but
/// `widget_id`) has its top left corner there.
fn apart(all: &BTreeMap<i32, Placement>, widget_id: i32, base: Placement) -> Placement {
    let mut placed = base;
    for _ in 0..64 {
        placed.x = placed.x.saturating_add(APART_STEP);
        placed.y = placed.y.saturating_add(APART_STEP);
        let taken = all
            .iter()
            .any(|(id, p)| *id != widget_id && p.x == placed.x && p.y == placed.y);
        if !taken {
            break;
        }
    }
    placed
}

/// Takes `widget_id` out of its stack in `next`, leaving its placement where it is. Its stack
/// shows the widget that took its place when it was the one shown.
fn leave(next: &mut BTreeMap<i32, Placement>, widget_id: i32) {
    let Some(slot) = next.get(&widget_id).and_then(|p| p.stack) else {
        return;
    };
    let before = members(next, slot.id);
    let at = before.iter().position(|id| *id == widget_id).unwrap_or(0);
    if let Some(p) = next.get_mut(&widget_id) {
        p.stack = None;
    }
    let rest: Vec<i32> = before.into_iter().filter(|id| *id != widget_id).collect();
    for (order, id) in rest.iter().enumerate() {
        if let Some(slot) = next.get_mut(id).and_then(|p| p.stack.as_mut()) {
            slot.order = order as u32;
        }
    }
    if slot.shown {
        if let Some(heir) = rest.get(at.min(rest.len().saturating_sub(1))) {
            show(next, *heir);
        }
    }
}

/// The stack of `widget_id` shows it, and none of its other widgets.
fn show(next: &mut BTreeMap<i32, Placement>, widget_id: i32) {
    let Some(id) = next
        .get(&widget_id)
        .and_then(|p| p.stack)
        .map(|slot| slot.id)
    else {
        return;
    };
    for (each, p) in next.iter_mut() {
        if let Some(slot) = p.stack.as_mut().filter(|slot| slot.id == id) {
            slot.shown = *each == widget_id;
        }
    }
}

/// The placements in `all` made consistent, whatever wrote them: a stack of one widget is a
/// plain widget; a stack's widgets are numbered from 0 in their order; it shows exactly one of
/// them (the first marked shown, else its first); and each of them has the place and size of
/// the one shown, kept as a size the user chose, so Android's own sizes never pull one apart.
pub fn normalized(all: &BTreeMap<i32, Placement>) -> BTreeMap<i32, Placement> {
    let mut next = all.clone();
    let ids: BTreeSet<u32> = all
        .values()
        .filter_map(|p| p.stack.map(|slot| slot.id))
        .collect();
    for id in ids {
        let members = members(&next, id);
        if members.len() < 2 {
            for widget_id in members {
                if let Some(p) = next.get_mut(&widget_id) {
                    p.stack = None;
                }
            }
            continue;
        }
        let shown = members
            .iter()
            .copied()
            .find(|widget_id| {
                next.get(widget_id)
                    .and_then(|p| p.stack)
                    .is_some_and(|slot| slot.shown)
            })
            .unwrap_or(members[0]);
        let Some(lead) = next.get(&shown).copied() else {
            continue;
        };
        for (order, widget_id) in members.iter().enumerate() {
            if let Some(p) = next.get_mut(widget_id) {
                *p = Placement {
                    x: lead.x,
                    y: lead.y,
                    width_dp: lead.width_dp,
                    height_dp: lead.height_dp,
                    resized: true,
                    stack: Some(StackSlot {
                        id,
                        order: order as u32,
                        shown: *widget_id == shown,
                    }),
                };
            }
        }
    }
    next
}

/// The placements of `after` that differ from `before`.
fn changed(
    before: &BTreeMap<i32, Placement>,
    after: BTreeMap<i32, Placement>,
) -> BTreeMap<i32, Placement> {
    after
        .into_iter()
        .filter(|(id, p)| before.get(id) != Some(p))
        .collect()
}

/// The slot of `widget_id`'s stack, or why the change cannot be made.
fn slot_of(all: &BTreeMap<i32, Placement>, widget_id: i32) -> Result<StackSlot, StackRefusal> {
    all.get(&widget_id)
        .ok_or(StackRefusal::NoWidget(widget_id))?
        .stack
        .ok_or(StackRefusal::NotStacked(widget_id))
}

/// The placements that change when `change` is made to the stack of `widget_id`, among the
/// placements `all` of the user's widgets, whose descriptions `providers` holds. Nothing
/// changes when it is refused.
pub fn arrange(
    all: &BTreeMap<i32, Placement>,
    providers: &BTreeMap<i32, WidgetProvider>,
    widget_id: i32,
    change: StackChange,
) -> Result<BTreeMap<i32, Placement>, StackRefusal> {
    let all = &normalized(all);
    if !all.contains_key(&widget_id) {
        return Err(StackRefusal::NoWidget(widget_id));
    }
    let mut next = all.clone();
    match change {
        StackChange::Join { onto } => {
            let target = *all.get(&onto).ok_or(StackRefusal::NoWidget(onto))?;
            let own = all[&widget_id].stack;
            if onto == widget_id
                || matches!((own, target.stack), (Some(a), Some(b)) if a.id == b.id)
            {
                return Err(StackRefusal::SameStack(widget_id));
            }
            let provider = providers
                .get(&widget_id)
                .ok_or(StackRefusal::NoWidget(widget_id))?;
            if !fits(provider, target.width_dp, target.height_dp) {
                return Err(StackRefusal::Size {
                    widget_id,
                    width_dp: target.width_dp,
                    height_dp: target.height_dp,
                });
            }
            leave(&mut next, widget_id);
            let id = match next[&onto].stack {
                Some(slot) => slot.id,
                None => {
                    let id = new_stack_id(&next);
                    if let Some(p) = next.get_mut(&onto) {
                        p.stack = Some(StackSlot {
                            id,
                            order: 0,
                            shown: true,
                        });
                    }
                    id
                }
            };
            let order = members(&next, id).len() as u32;
            let target = next[&onto];
            next.insert(
                widget_id,
                Placement {
                    stack: Some(StackSlot {
                        id,
                        order,
                        shown: true,
                    }),
                    resized: true,
                    ..target
                },
            );
            show(&mut next, widget_id);
        }
        StackChange::Show => {
            slot_of(all, widget_id)?;
            show(&mut next, widget_id);
        }
        StackChange::Move { to } => {
            let slot = slot_of(all, widget_id)?;
            let mut order: Vec<i32> = members(all, slot.id)
                .into_iter()
                .filter(|id| *id != widget_id)
                .collect();
            let to = (to as usize).min(order.len());
            order.insert(to, widget_id);
            for (place, id) in order.iter().enumerate() {
                if let Some(slot) = next.get_mut(id).and_then(|p| p.stack.as_mut()) {
                    slot.order = place as u32;
                }
            }
        }
        StackChange::TakeOut => {
            slot_of(all, widget_id)?;
            leave(&mut next, widget_id);
            let base = next[&widget_id];
            let moved = apart(&next, widget_id, base);
            next.insert(widget_id, moved);
        }
        StackChange::Break => {
            let slot = slot_of(all, widget_id)?;
            let members = members(all, slot.id);
            let shown = members
                .iter()
                .copied()
                .find(|id| all[id].stack.is_some_and(|s| s.shown))
                .unwrap_or(members[0]);
            if let Some(p) = next.get_mut(&shown) {
                p.stack = None;
            }
            for id in members.into_iter().filter(|id| *id != shown) {
                if let Some(p) = next.get_mut(&id) {
                    p.stack = None;
                }
                let base = next[&id];
                let moved = apart(&next, id, base);
                next.insert(id, moved);
            }
        }
    }
    Ok(changed(all, normalized(&next)))
}

/// The placements that change when the window of `widget_id` reports it is at `asked`: the
/// placement the service kept for it otherwise. The widget a stack shows takes its stack with
/// it: each of the stack's widgets goes to the same place and size, the size kept within what
/// every one of them allows. A hidden one keeps its stack's place and size, whatever its
/// window says. A widget in no stack is placed as asked.
pub fn follow(
    all: &BTreeMap<i32, Placement>,
    providers: &BTreeMap<i32, WidgetProvider>,
    widget_id: i32,
    asked: Placement,
) -> BTreeMap<i32, Placement> {
    let all = &normalized(all);
    let Some(slot) = all.get(&widget_id).and_then(|p| p.stack) else {
        let mut next = all.clone();
        next.insert(
            widget_id,
            Placement {
                stack: None,
                ..asked
            },
        );
        return changed(all, next);
    };
    if !slot.shown {
        return BTreeMap::new();
    }
    let members = members(all, slot.id);
    let (mut width, mut height) = (asked.width_dp, asked.height_dp);
    // Twice round, so a later widget's limit that moved the size is checked by the earlier
    // ones again.
    for _ in 0..2 {
        for id in &members {
            if let Some(provider) = providers.get(id) {
                (width, height) = clamp_size(provider, width, height);
            }
        }
    }
    let mut next = all.clone();
    for id in members {
        if let Some(p) = next.get_mut(&id) {
            p.x = asked.x;
            p.y = asked.y;
            p.width_dp = width;
            p.height_dp = height;
            p.resized = true;
        }
    }
    changed(all, normalized(&next))
}

/// The placements that change when `widget_id` is removed: it leaves its stack as taking it out
/// would, and a stack left with one widget is a plain widget again. The removed widget itself
/// is not among them.
pub fn after_removal(all: &BTreeMap<i32, Placement>, widget_id: i32) -> BTreeMap<i32, Placement> {
    let all = &normalized(all);
    let mut next = all.clone();
    leave(&mut next, widget_id);
    next.remove(&widget_id);
    changed(all, normalized(&next))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::{RESIZE_HORIZONTAL, RESIZE_VERTICAL};

    fn provider(min: (u32, u32), max: (u32, u32), resize_mode: u32) -> WidgetProvider {
        WidgetProvider {
            provider: "com.example/.W".into(),
            min_width_dp: min.0,
            min_height_dp: min.1,
            default_width_dp: min.0,
            default_height_dp: min.1,
            max_width_dp: max.0,
            max_height_dp: max.1,
            resize_mode,
            ..WidgetProvider::default()
        }
    }

    fn flexible() -> WidgetProvider {
        provider((60, 60), (0, 0), RESIZE_HORIZONTAL | RESIZE_VERTICAL)
    }

    fn at(x: i32, y: i32, w: u32, h: u32) -> Placement {
        Placement {
            x,
            y,
            width_dp: w,
            height_dp: h,
            resized: false,
            stack: None,
        }
    }

    /// Three widgets apart: a clock at 100,100 (200 by 120 dp), a calendar and a battery.
    fn desk() -> (BTreeMap<i32, Placement>, BTreeMap<i32, WidgetProvider>) {
        let all = BTreeMap::from([
            (1, at(100, 100, 200, 120)),
            (2, at(400, 100, 150, 150)),
            (3, at(700, 100, 100, 100)),
        ]);
        let providers = BTreeMap::from([(1, flexible()), (2, flexible()), (3, flexible())]);
        (all, providers)
    }

    fn apply(all: &mut BTreeMap<i32, Placement>, changes: BTreeMap<i32, Placement>) {
        all.extend(changes);
    }

    fn make(
        all: &mut BTreeMap<i32, Placement>,
        providers: &BTreeMap<i32, WidgetProvider>,
        widget_id: i32,
        change: StackChange,
    ) {
        let changes = arrange(all, providers, widget_id, change).unwrap();
        all.extend(changes);
    }

    fn stacked(all: &BTreeMap<i32, Placement>, id: i32) -> Option<StackSlot> {
        all[&id].stack
    }

    #[test]
    fn fr12_creating_a_widget_stack_puts_the_chosen_widget_in_the_widgets_place() {
        let (mut all, providers) = desk();
        let changes = arrange(&all, &providers, 2, StackChange::Join { onto: 1 }).unwrap();
        apply(&mut all, changes);
        let clock = stacked(&all, 1).unwrap();
        let calendar = stacked(&all, 2).unwrap();
        assert_eq!(clock.id, calendar.id);
        assert!(clock.id > 0);
        assert_eq!((clock.order, calendar.order), (0, 1));
        // The widget that joined is the one shown; the clock is hidden, not drawn.
        assert!(calendar.shown && !clock.shown);
        assert!(is_drawn(&all[&2]) && !is_drawn(&all[&1]));
        // It takes the stack's place and size, kept as a size the user chose.
        assert_eq!((all[&2].x, all[&2].y), (100, 100));
        assert_eq!((all[&2].width_dp, all[&2].height_dp), (200, 120));
        assert!(all[&2].resized && all[&1].resized);
        assert_eq!(dots(&all, 1), Some((2, 1)));
        // The widget left alone is drawn and has no dots.
        assert!(is_drawn(&all[&3]));
        assert_eq!(dots(&all, 3), None);
    }

    #[test]
    fn fr12_a_widget_dropped_on_a_stack_joins_it_and_is_shown() {
        let (mut all, providers) = desk();
        make(&mut all, &providers, 2, StackChange::Join { onto: 1 });
        // Dropped on the stack, by way of any of its widgets.
        make(&mut all, &providers, 3, StackChange::Join { onto: 1 });
        let id = stacked(&all, 1).unwrap().id;
        assert_eq!(members(&all, id), vec![1, 2, 3]);
        assert_eq!(dots(&all, 2), Some((3, 2)));
        assert!(is_drawn(&all[&3]));
        assert!(!is_drawn(&all[&1]) && !is_drawn(&all[&2]));
        // Joining the stack it is in already changes nothing.
        assert_eq!(
            arrange(&all, &providers, 3, StackChange::Join { onto: 2 }),
            Err(StackRefusal::SameStack(3))
        );
        assert_eq!(
            arrange(&all, &providers, 3, StackChange::Join { onto: 3 }),
            Err(StackRefusal::SameStack(3))
        );
        assert_eq!(
            arrange(&all, &providers, 3, StackChange::Join { onto: 99 }),
            Err(StackRefusal::NoWidget(99))
        );
    }

    #[test]
    fn fr12_a_widget_that_cannot_take_the_stacks_size_is_refused() {
        let (all, mut providers) = desk();
        // At most 150 dp across: it cannot be 200 dp wide.
        providers.insert(3, provider((60, 60), (150, 0), RESIZE_VERTICAL));
        let refused = arrange(&all, &providers, 3, StackChange::Join { onto: 1 });
        assert_eq!(
            refused,
            Err(StackRefusal::Size {
                widget_id: 3,
                width_dp: 200,
                height_dp: 120
            })
        );
        let why = refused.unwrap_err().to_string();
        assert!(why.contains("200 by 120 dp"), "{why}");
        // One that is not resized at all fits only at its own size.
        let fixed = provider((200, 120), (0, 0), 0);
        assert!(fits(&fixed, 200, 120));
        assert!(!fits(&fixed, 201, 120));
        assert!(fits(&flexible(), 200, 120));
    }

    #[test]
    fn fr12_switching_shows_the_next_or_previous_widget_coming_round() {
        let (mut all, providers) = desk();
        make(&mut all, &providers, 2, StackChange::Join { onto: 1 });
        make(&mut all, &providers, 3, StackChange::Join { onto: 1 });
        // 3 is shown, last: the next comes round to the first.
        assert_eq!(step(&all, 3, true), Some(1));
        assert_eq!(step(&all, 3, false), Some(2));
        make(&mut all, &providers, 1, StackChange::Show);
        assert!(is_drawn(&all[&1]));
        assert!(!is_drawn(&all[&2]) && !is_drawn(&all[&3]));
        assert_eq!(dots(&all, 3), Some((3, 0)));
        assert_eq!(step(&all, 1, false), Some(3));
        // A widget in no stack does not switch.
        let (plain, _) = desk();
        assert_eq!(step(&plain, 1, true), None);
        assert_eq!(
            arrange(&plain, &providers, 1, StackChange::Show),
            Err(StackRefusal::NotStacked(1))
        );
    }

    #[test]
    fn fr12_reordering_a_stack_moves_one_widget_and_keeps_the_one_shown() {
        let (mut all, providers) = desk();
        make(&mut all, &providers, 2, StackChange::Join { onto: 1 });
        make(&mut all, &providers, 3, StackChange::Join { onto: 1 });
        let id = stacked(&all, 1).unwrap().id;
        make(&mut all, &providers, 3, StackChange::Move { to: 0 });
        assert_eq!(members(&all, id), vec![3, 1, 2]);
        assert!(is_drawn(&all[&3]));
        assert_eq!(dots(&all, 3), Some((3, 0)));
        // A place past the end is the end.
        make(&mut all, &providers, 3, StackChange::Move { to: 99 });
        assert_eq!(members(&all, id), vec![1, 2, 3]);
    }

    #[test]
    fn fr12_a_widget_taken_out_of_a_stack_is_placed_on_its_own() {
        let (mut all, providers) = desk();
        make(&mut all, &providers, 2, StackChange::Join { onto: 1 });
        make(&mut all, &providers, 3, StackChange::Join { onto: 1 });
        // The one shown goes; the one that took its place is shown.
        make(&mut all, &providers, 3, StackChange::TakeOut);
        assert_eq!(all[&3].stack, None);
        assert!(is_drawn(&all[&3]));
        assert_eq!((all[&3].x, all[&3].y), (148, 148), "beside the stack");
        assert_eq!((all[&3].width_dp, all[&3].height_dp), (200, 120));
        let id = stacked(&all, 1).unwrap().id;
        assert_eq!(members(&all, id), vec![1, 2]);
        assert!(is_drawn(&all[&2]));
        // Taking out one of two leaves a plain widget, where the stack was.
        make(&mut all, &providers, 1, StackChange::TakeOut);
        assert_eq!(all[&1].stack, None);
        assert_eq!(all[&2].stack, None);
        assert!(is_drawn(&all[&1]) && is_drawn(&all[&2]));
        assert_eq!((all[&2].x, all[&2].y), (100, 100));
        assert_ne!((all[&1].x, all[&1].y), (all[&3].x, all[&3].y));
    }

    #[test]
    fn fr12_breaking_a_stack_places_each_widget_on_its_own() {
        let (mut all, providers) = desk();
        make(&mut all, &providers, 2, StackChange::Join { onto: 1 });
        make(&mut all, &providers, 3, StackChange::Join { onto: 1 });
        make(&mut all, &providers, 1, StackChange::Break);
        assert!(all.values().all(|p| p.stack.is_none() && is_drawn(p)));
        // The one shown stays; the others are set apart, none on another.
        assert_eq!((all[&3].x, all[&3].y), (100, 100));
        let corners: BTreeSet<(i32, i32)> = all.values().map(|p| (p.x, p.y)).collect();
        assert_eq!(corners.len(), 3);
        assert_eq!(
            arrange(&all, &providers, 1, StackChange::Break),
            Err(StackRefusal::NotStacked(1))
        );
    }

    #[test]
    fn fr12_moving_or_resizing_the_widget_shown_takes_its_stack_with_it() {
        let (mut all, mut providers) = desk();
        make(&mut all, &providers, 2, StackChange::Join { onto: 1 });
        // The hidden clock allows at most 250 dp across.
        providers.insert(1, provider((60, 60), (250, 0), 3));
        let changes = follow(&all, &providers, 2, at(10, 20, 300, 130));
        apply(&mut all, changes);
        for id in [1, 2] {
            assert_eq!(
                (
                    all[&id].x,
                    all[&id].y,
                    all[&id].width_dp,
                    all[&id].height_dp
                ),
                (10, 20, 250, 130)
            );
        }
        // A hidden widget's window does not move the stack.
        assert!(follow(&all, &providers, 1, at(500, 500, 100, 100)).is_empty());
        // A widget in no stack goes where it is asked.
        let moved = follow(&all, &providers, 3, at(1, 2, 100, 100));
        assert_eq!(moved.get(&3).map(|p| (p.x, p.y)), Some((1, 2)));
    }

    #[test]
    fn fr12_a_removed_widget_leaves_its_stack() {
        let (mut all, providers) = desk();
        make(&mut all, &providers, 2, StackChange::Join { onto: 1 });
        make(&mut all, &providers, 3, StackChange::Join { onto: 1 });
        let changes = after_removal(&all, 3);
        assert!(!changes.contains_key(&3));
        apply(&mut all, changes);
        all.remove(&3);
        assert!(is_drawn(&all[&2]));
        assert_eq!(dots(&all, 1), Some((2, 1)));
        let changes = after_removal(&all, 2);
        apply(&mut all, changes);
        all.remove(&2);
        assert_eq!(all[&1].stack, None);
    }

    #[test]
    fn nfr5_a_stack_written_badly_is_made_whole_again() {
        let slot = |order, shown| {
            Some(StackSlot {
                id: 7,
                order,
                shown,
            })
        };
        let all = BTreeMap::from([
            (
                1,
                Placement {
                    stack: slot(5, false),
                    ..at(0, 0, 100, 100)
                },
            ),
            (
                2,
                Placement {
                    stack: slot(9, false),
                    ..at(50, 50, 120, 90)
                },
            ),
            (
                3,
                Placement {
                    stack: Some(StackSlot {
                        id: 8,
                        order: 0,
                        shown: false,
                    }),
                    ..at(9, 9, 100, 100)
                },
            ),
        ]);
        let fixed = normalized(&all);
        // None marked shown: the first is; both take its place; numbered from 0.
        assert_eq!(fixed[&1].stack, slot(0, true));
        assert_eq!(fixed[&2].stack, slot(1, false));
        assert_eq!((fixed[&2].x, fixed[&2].width_dp), (0, 100));
        // A stack of one is a plain widget.
        assert_eq!(fixed[&3].stack, None);
        assert!(is_drawn(&fixed[&3]));
    }
}
