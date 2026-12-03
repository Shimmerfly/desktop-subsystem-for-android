//! The widgets of the user's Android as borderless windows on the user's desktop, as every
//! host shows them.
//!
//! A host's window manager watches the widgets placed on the user's desktop over the local API
//! and shows each one in a window of its own that belongs to the desktop: below every other
//! window, and in neither the task bar nor the window switcher ([`service::sync`]). The window
//! shows the widget's latest frame, a PNG image with an alpha channel, so a widget with rounded
//! corners or a see-through background looks as it does on a phone. The image is Android's at
//! its own size and is never scaled ([`geometry::unscaled`]). Nothing is drawn over the
//! widget, not even while the pointer is over it, so the widget's own buttons stay free to
//! click in every corner. A right click opens the widget's menu at the pointer, and the menu
//! key opens it under the widget ([`menu`]).
//!
//! A press, a move and a release inside the widget go to the widget's view in Android, so its
//! buttons and lists work and an app it opens shows as a window. A press that moves before
//! [`geometry::HOLD_TO_MOVE`] is the widget's own (a list scrolls), and a tap stays a tap
//! ([`gesture::Gesture`]).
//!
//! A long press anywhere on the widget edits it as Android's home screen does: a finger or a
//! pen held on it, or the mouse's left button held, for [`geometry::HOLD_TO_MOVE`] without
//! moving past the drag threshold. Android's press is cancelled then, so the long press never
//! also clicks. The widget stays where it is, at its own size and in its own colors, with no
//! shadow, inside a frame of four white corner brackets joined by thin lines a little outside
//! its edges, as a phone's home screen frames a widget it picked up
//! ([`geometry::edit_layout`], [`paint::draw_edited`]). Dragging on moves it; letting go without moving opens its card
//! under it ([`card`]): the app's name with an info button, and its actions (Widget settings,
//! Resize, Create widget stack, Edit stack, Remove from home). While it is edited, dragging it
//! moves it (dropped on another widget, it joins that widget's stack), a click on it opens the
//! card again, its corner brackets and edges resize it within what the widget allows
//! ([`geometry::edit_hit_test`]), and Esc, a click anywhere else, or the end
//! of a move or a resize ends the edit. The window is also resized by its edges when it is
//! not edited ([`geometry::hit_test`]). While it is resized, its size goes to Android when the
//! drag pauses and when it ends ([`gesture::ResizeReports`]), and its last image shows
//! unscaled meanwhile. The service is told where the window is and how large, in its
//! monitor's pixels and Android's density there; the service remembers it and tells Android,
//! which draws the widget at that size and tells the widget's app its size in dp, so the app
//! can pick the layout that fits.
//!
//! - [`geometry`]: where the parts of a widget window are, at a monitor's scale.
//! - [`gesture`]: what a press is doing, and when a resize passes its size on.
//! - [`menu`]: what the widget's menu offers.
//! - [`card`]: the card a long press opens under the widget: its parts, where it goes, and its
//!   picture.
//! - [`keyboard`]: moving and resizing a widget with the arrow keys after the menu's Move or
//!   Size, and the keys that open the menu (the menu key, Shift+F10, Enter, Space).
//! - [`service`]: the commands and reports between the windows and the service, and the watch.
//! - [`desk`]: the widget windows' behaviour for a host that draws them itself (Linux, macOS):
//!   everything but the windows themselves, which the host makes and moves as it is told.
//! - [`paint`]: their pictures, drawn on the CPU.
//! - [`stack`]: a widget stack's window: switching it with the wheel, a swipe or the arrows,
//!   its position dots, and dropping a widget on it.
//!
//! The Windows host keeps its own window procedure, its Fluent menu and the text of the card,
//! on top of the same geometry, gestures, menu, card, pictures and watch.

pub mod card;
pub mod desk;
pub mod geometry;
pub mod gesture;
pub mod keyboard;
pub mod menu;
pub mod paint;
pub mod service;
pub mod stack;

pub use geometry::*;
pub use gesture::*;
pub use service::*;
