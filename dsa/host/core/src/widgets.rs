//! The widgets of a user's Android, placed on the host's desktop.
//!
//! The guest's agent hosts each widget the user placed and draws it; the host shows each one
//! in a window of its own on the desktop. This module holds what both sides of the host
//! agree on: the widgets and their frames as the host keeps them, the checks a widget's
//! description and frames pass before they go on ([`checked_provider`], [`checked_frame`]),
//! so a bad guest can neither crash the host nor make it hold more than a bounded amount,
//! the sizes in dp a window's pixels come to ([`dp_of`]), and where each user's widget
//! windows are ([`WidgetPlacements`]).
//!
//! A dp (density-independent pixel) is one pixel at a density of 160 dots per inch. A host
//! device-independent pixel is 1/96 inch, and Android draws at 131 dpi at a scale of 100%
//! (rounded to 130), so a dp is Android's desktop dp of 1/117.23 inch, a widget's size in dp
//! is 1.22 times its window's size in the host's device-independent pixels, and the same
//! physical size on a monitor of any scale.
//!
//! ```text
//! <dir>/users/<user>.widgets.json   {"12": {"x": 64, "y": 64, "width_dp": 180, "height_dp": 110}}
//! ```
//!
//! A widget in a stack has its place in it too:
//! `"stack": {"id": 1, "order": 0, "shown": true}` ([`crate::widget_stacks`]).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;

use dsa_protocol::control;
use serde::{Deserialize, Serialize};

use crate::compositor::window_sizing::DENSITY_AT_BASE_DPI;
use crate::settings::{read_json, user_file_stem, write_json};

/// The longest provider name the host takes, in bytes. A component name is a package and a
/// class, a few dozen bytes.
pub const MAX_PROVIDER_BYTES: usize = 512;

/// The longest label or package the host keeps, in characters. A longer one is cut.
pub const MAX_LABEL_CHARS: usize = 256;

/// The largest preview the host takes, in bytes of PNG. A larger one is left out and the
/// widget is still listed.
pub const MAX_PREVIEW_BYTES: usize = 48 * 1024;

/// The most widgets a gallery lists. A guest that offers more has the rest left out.
pub const MAX_PROVIDERS: usize = 512;

/// The most previews one request asks for. A gallery asks for the widgets it shows, which
/// are fewer; the rest are left out of the request.
pub const MAX_PREVIEWS_ASKED: usize = 64;

/// The most widgets the host keeps placed at once.
pub const MAX_WIDGETS: usize = 64;

/// The largest frame the host takes, in bytes of PNG.
pub const MAX_FRAME_BYTES: usize = 512 * 1024;

/// The largest side of a widget, in pixels and in dp.
pub const MAX_SIDE: u32 = 4096;

/// The smallest side of a widget window, in dp, whatever its widget asks for: a window this
/// small (40 of the host's device-independent pixels, as a dp is 0.819 of one, so 40 / 0.819
/// dp) can still be grabbed and resized.
pub const MIN_SIDE_DP: u32 = 49;

/// The density at which a dp is one pixel: a dp is 1/160 inch.
pub const BASE_DPI: u32 = 160;

/// Resize mode bits.
pub const RESIZE_HORIZONTAL: u32 = 1;
pub const RESIZE_VERTICAL: u32 = 2;

/// One widget an app in the guest offers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WidgetProvider {
    /// The provider's component, as `package/class`.
    pub provider: String,
    pub package_name: String,
    pub label: String,
    /// A PNG image; empty for none.
    pub preview_png: Vec<u8>,
    pub min_width_dp: u32,
    pub min_height_dp: u32,
    pub default_width_dp: u32,
    pub default_height_dp: u32,
    /// 0 for no limit.
    pub max_width_dp: u32,
    pub max_height_dp: u32,
    /// [`RESIZE_HORIZONTAL`] and [`RESIZE_VERTICAL`] bits.
    pub resize_mode: u32,
    pub needs_configuration: bool,
    /// The name of the app that offers the widget; empty when the guest did not say.
    pub app_label: String,
    /// Whether a placed widget can be set up again: its app says so and it has a setup. Its
    /// menu offers "Widget settings" only then.
    pub reconfigurable: bool,
}

/// Where a widget's preview comes from, best first: the layout its app gives for a preview,
/// which Android draws at the widget's default size; the app's preview image; the app's icon,
/// for a widget that has neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PreviewSource {
    /// Android did not say, or the widget has no preview.
    #[default]
    None,
    Layout,
    Image,
    Icon,
}

impl PreviewSource {
    /// The source a wire value names; [`PreviewSource::None`] for one it does not know.
    pub fn from_wire(value: i32) -> PreviewSource {
        match value {
            1 => PreviewSource::Layout,
            2 => PreviewSource::Image,
            3 => PreviewSource::Icon,
            _ => PreviewSource::None,
        }
    }

    /// The wire value of this source, the same in the control channel and the local API.
    pub fn to_wire(self) -> i32 {
        match self {
            PreviewSource::None => 0,
            PreviewSource::Layout => 1,
            PreviewSource::Image => 2,
            PreviewSource::Icon => 3,
        }
    }

    /// The source's name as `dsa widgets previews` prints it.
    pub fn name(self) -> &'static str {
        match self {
            PreviewSource::None => "none",
            PreviewSource::Layout => "layout",
            PreviewSource::Image => "image",
            PreviewSource::Icon => "icon",
        }
    }
}

/// One widget's preview, as a gallery shows it once the user opens the widget's app.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WidgetPreview {
    /// The provider's component, as `package/class`.
    pub provider: String,
    /// A PNG image; empty for none.
    pub png: Vec<u8>,
    pub source: PreviewSource,
}

/// An app's icon, for a gallery grouped by app.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppIcon {
    pub package_name: String,
    /// A PNG image; empty for none.
    pub png: Vec<u8>,
}

/// The widgets on offer as a gallery grouped by app reads them: the widgets without their
/// previews, and each app's icon once.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WidgetGallery {
    pub providers: Vec<WidgetProvider>,
    pub app_icons: Vec<AppIcon>,
}

/// The widgets one app offers, as a gallery grouped by app shows them: the app, by its name
/// and icon, and its widgets in label order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WidgetApp {
    pub package_name: String,
    /// The app's name; its package when Android did not say.
    pub app_label: String,
    /// A PNG image; empty for none.
    pub icon_png: Vec<u8>,
    pub widgets: Vec<WidgetProvider>,
}

fn label_key(label: &str, tie: &str) -> (String, String) {
    (label.to_lowercase(), tie.to_string())
}

/// The widgets on offer grouped by the app that offers them, one entry per app, so an app
/// with hundreds of widgets takes one line until the user opens it. Apps are in name order
/// (ignoring case, then by package), each app's widgets in label order (ignoring case, then
/// by provider). An app's name is the first one its widgets give, else its package; its icon
/// is the one in `icons` for its package, else none.
pub fn group_by_app(providers: &[WidgetProvider], icons: &[AppIcon]) -> Vec<WidgetApp> {
    let mut apps: Vec<WidgetApp> = Vec::new();
    for provider in providers {
        let package = if provider.package_name.is_empty() {
            provider
                .provider
                .split_once('/')
                .map(|(package, _)| package)
                .unwrap_or(&provider.provider)
        } else {
            &provider.package_name
        };
        let at = match apps.iter().position(|app| app.package_name == package) {
            Some(at) => at,
            None => {
                apps.push(WidgetApp {
                    package_name: package.to_string(),
                    icon_png: icons
                        .iter()
                        .find(|icon| icon.package_name == package)
                        .map(|icon| icon.png.clone())
                        .unwrap_or_default(),
                    ..WidgetApp::default()
                });
                apps.len() - 1
            }
        };
        let app = &mut apps[at];
        if app.app_label.is_empty() && !provider.app_label.trim().is_empty() {
            app.app_label = provider.app_label.clone();
        }
        app.widgets.push(provider.clone());
    }
    for app in &mut apps {
        if app.app_label.is_empty() {
            app.app_label = app.package_name.clone();
        }
        app.widgets
            .sort_by_key(|widget| label_key(&widget.label, &widget.provider));
    }
    apps.sort_by_key(|app| label_key(&app.app_label, &app.package_name));
    apps
}

/// The providers a preview request asks for, from what a caller asked: each one once, in the
/// order asked, only those that can be a provider's component, and at most
/// [`MAX_PREVIEWS_ASKED`].
pub fn previews_to_ask(asked: &[String]) -> Vec<String> {
    let mut wanted: Vec<String> = Vec::new();
    for provider in asked {
        if wanted.len() >= MAX_PREVIEWS_ASKED {
            break;
        }
        if valid_provider_name(provider) && !wanted.contains(provider) {
            wanted.push(provider.clone());
        }
    }
    wanted
}

/// The previews Android drew, in the order `asked` names them, each once: a preview of a
/// widget not asked for is dropped, and of two for the same widget the first is kept.
pub fn previews_in_asked_order(asked: &[String], drawn: Vec<WidgetPreview>) -> Vec<WidgetPreview> {
    let mut by_provider: HashMap<String, WidgetPreview> = HashMap::new();
    for preview in drawn {
        if asked.contains(&preview.provider) {
            by_provider
                .entry(preview.provider.clone())
                .or_insert(preview);
        }
    }
    asked
        .iter()
        .filter_map(|provider| by_provider.remove(provider))
        .collect()
}

/// Checks a widget's preview from the guest: a provider that is no component is refused; an
/// image too large or not a PNG is left out, and a source Android did not name becomes none.
pub fn checked_preview(message: control::WidgetPreview) -> Result<WidgetPreview, String> {
    if !valid_provider_name(&message.provider) {
        return Err(format!(
            "the preview's provider {:?} is not a component name",
            message.provider.chars().take(80).collect::<String>()
        ));
    }
    let png = if message.preview_png.len() <= MAX_PREVIEW_BYTES && is_png(&message.preview_png) {
        message.preview_png
    } else {
        Vec::new()
    };
    let source = if png.is_empty() {
        PreviewSource::None
    } else {
        PreviewSource::from_wire(message.source)
    };
    Ok(WidgetPreview {
        provider: message.provider,
        png,
        source,
    })
}

/// Checks an app's icon from the guest: a package name that is no package is refused, and
/// an icon too large or not a PNG is left out.
pub fn checked_app_icon(message: control::WidgetAppIcon) -> Result<AppIcon, String> {
    let package = &message.package_name;
    let valid = !package.is_empty()
        && package.len() <= MAX_PROVIDER_BYTES
        && package.split('.').all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    if !valid {
        return Err(format!(
            "the icon's app {:?} is not a package name",
            package.chars().take(80).collect::<String>()
        ));
    }
    let png = if message.icon_png.len() <= MAX_PREVIEW_BYTES && is_png(&message.icon_png) {
        message.icon_png
    } else {
        Vec::new()
    };
    Ok(AppIcon {
        package_name: message.package_name,
        png,
    })
}

/// Where a widget's window is: its top left corner in the host's physical screen pixels,
/// and its size in dp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub width_dp: u32,
    pub height_dp: u32,
    /// Whether the user chose the window's size. Until they do, the window follows its
    /// widget's default size as it grows ([`refreshed_placement`]); after, it keeps theirs.
    /// The service keeps it; the local API does not carry it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resized: bool,
    /// The widget stack the window is in, if any ([`crate::widget_stacks`]). A placement kept
    /// before stacks existed has none, and one in no stack is written without it, so the file
    /// reads the same either way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<StackSlot>,
}

pub use crate::widget_stacks::StackSlot;

/// One widget placed on the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Widget {
    pub widget_id: i32,
    pub provider: WidgetProvider,
    pub placement: Placement,
}

/// What a widget shows: a PNG image of `width` by `height` pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetFrame {
    pub widget_id: i32,
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

/// A change to the placed widgets, as a watcher hears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetEvent {
    /// A widget was placed, or described again.
    Placed(Widget),
    /// What a widget shows now.
    Frame(WidgetFrame),
    /// The widget is gone.
    Removed { widget_id: i32 },
    /// Android said which widgets it has, as it does each time it connects: any other is
    /// gone. The service forgets the placements of the others.
    Listed(Vec<i32>),
}

/// Why a request about widgets was not carried out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetError {
    /// The Android is not running; the detail says so in words a person can act on.
    NotRunning(String),
    /// Android refused, or did not answer; the detail says why.
    Refused(String),
}

impl std::fmt::Display for WidgetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WidgetError::NotRunning(why) | WidgetError::Refused(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for WidgetError {}

/// The size a widget window asks for: its pixels on its monitor, the monitor's density,
/// and the same size in dp, which the widget's app is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WidgetSize {
    pub width: u32,
    pub height: u32,
    pub density_dpi: u32,
    pub width_dp: u32,
    pub height_dp: u32,
}

impl WidgetSize {
    /// The size of a window of `width` by `height` pixels on a monitor of `density_dpi`
    /// (0 is taken as the density at 100%, 130), with each side kept between 1 and
    /// [`MAX_SIDE`].
    pub fn of_pixels(width: u32, height: u32, density_dpi: u32) -> WidgetSize {
        let density_dpi = if density_dpi == 0 {
            DENSITY_AT_BASE_DPI
        } else {
            density_dpi.clamp(40, 1280)
        };
        let width = width.clamp(1, MAX_SIDE);
        let height = height.clamp(1, MAX_SIDE);
        WidgetSize {
            width,
            height,
            density_dpi,
            width_dp: dp_of(width, density_dpi),
            height_dp: dp_of(height, density_dpi),
        }
    }

    pub fn to_control(self, widget_id: i32) -> control::ResizeWidget {
        control::ResizeWidget {
            widget_id,
            width: self.width,
            height: self.height,
            density_dpi: self.density_dpi,
            width_dp: self.width_dp,
            height_dp: self.height_dp,
        }
    }
}

/// `px` pixels at `density_dpi`, in dp, rounded to the nearest; at least 1 for any `px`
/// above 0.
pub fn dp_of(px: u32, density_dpi: u32) -> u32 {
    if px == 0 {
        return 0;
    }
    let dpi = u64::from(if density_dpi == 0 {
        DENSITY_AT_BASE_DPI
    } else {
        density_dpi
    });
    let dp = (u64::from(px) * u64::from(BASE_DPI) + dpi / 2) / dpi;
    dp.clamp(1, u64::from(u32::MAX)) as u32
}

/// `dp` at `density_dpi`, in pixels, rounded to the nearest.
pub fn px_of(dp: u32, density_dpi: u32) -> u32 {
    let dpi = u64::from(if density_dpi == 0 {
        DENSITY_AT_BASE_DPI
    } else {
        density_dpi
    });
    let px = (u64::from(dp) * dpi + u64::from(BASE_DPI) / 2) / u64::from(BASE_DPI);
    px.min(u64::from(u32::MAX)) as u32
}

/// Whether `name` can be a provider's component: `package/class`, of printable characters,
/// no longer than [`MAX_PROVIDER_BYTES`].
pub fn valid_provider_name(name: &str) -> bool {
    let Some((package, class)) = name.split_once('/') else {
        return false;
    };
    !package.is_empty()
        && !class.is_empty()
        && name.len() <= MAX_PROVIDER_BYTES
        && !class.contains('/')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '$' | '/'))
}

fn cut(text: String) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    if text.chars().count() <= MAX_LABEL_CHARS {
        text
    } else {
        text.chars().take(MAX_LABEL_CHARS).collect()
    }
}

fn is_png(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG")
}

/// Checks a widget's description from the guest: a provider that is no component is
/// refused; a label too long is cut, a preview too large or not a PNG is left out, and sizes
/// are kept within [`MAX_SIDE`].
pub fn checked_provider(message: control::WidgetProvider) -> Result<WidgetProvider, String> {
    if !valid_provider_name(&message.provider) {
        return Err(format!(
            "the provider {:?} is not a component name",
            message.provider.chars().take(80).collect::<String>()
        ));
    }
    let side = |dp: u32| dp.min(MAX_SIDE);
    let preview_png =
        if message.preview_png.len() <= MAX_PREVIEW_BYTES && is_png(&message.preview_png) {
            message.preview_png
        } else {
            Vec::new()
        };
    Ok(WidgetProvider {
        provider: message.provider,
        package_name: cut(message.package_name),
        label: cut(message.label),
        preview_png,
        min_width_dp: side(message.min_width_dp),
        min_height_dp: side(message.min_height_dp),
        default_width_dp: side(message.default_width_dp),
        default_height_dp: side(message.default_height_dp),
        max_width_dp: side(message.max_width_dp),
        max_height_dp: side(message.max_height_dp),
        resize_mode: message.resize_mode & (RESIZE_HORIZONTAL | RESIZE_VERTICAL),
        needs_configuration: message.needs_configuration,
        app_label: cut(message.app_label),
        reconfigurable: message.reconfigurable,
    })
}

/// Checks a widget's frame from the guest: it is a PNG image within [`MAX_FRAME_BYTES`], of
/// a size from 1 to [`MAX_SIDE`] on each side.
pub fn checked_frame(message: control::WidgetFrame) -> Result<WidgetFrame, String> {
    if message.png.len() > MAX_FRAME_BYTES {
        return Err(format!(
            "a frame of widget {} is {} bytes, more than {MAX_FRAME_BYTES}",
            message.widget_id,
            message.png.len()
        ));
    }
    if !is_png(&message.png) {
        return Err(format!(
            "a frame of widget {} is not a PNG image",
            message.widget_id
        ));
    }
    if !(1..=MAX_SIDE).contains(&message.width) || !(1..=MAX_SIDE).contains(&message.height) {
        return Err(format!(
            "a frame of widget {} is {}x{} pixels",
            message.widget_id, message.width, message.height
        ));
    }
    Ok(WidgetFrame {
        widget_id: message.widget_id,
        width: message.width,
        height: message.height,
        png: message.png,
    })
}

/// The size in dp a widget window may have, from what the user asks for: within the
/// widget's minimum and maximum, at least [`MIN_SIDE_DP`], and the widget's default on a side
/// it cannot be resized along.
pub fn clamp_size(provider: &WidgetProvider, width_dp: u32, height_dp: u32) -> (u32, u32) {
    let side = |asked: u32, default: u32, min: u32, max: u32, resizable: bool| {
        let default = default_side(default, min);
        let asked = if resizable { asked } else { default };
        let lower = min.clamp(MIN_SIDE_DP, MAX_SIDE);
        let upper = if max == 0 {
            MAX_SIDE
        } else {
            max.clamp(lower, MAX_SIDE)
        };
        asked.clamp(lower, upper)
    };
    (
        side(
            width_dp,
            provider.default_width_dp,
            provider.min_width_dp,
            provider.max_width_dp,
            provider.resize_mode & RESIZE_HORIZONTAL != 0,
        ),
        side(
            height_dp,
            provider.default_height_dp,
            provider.min_height_dp,
            provider.max_height_dp,
            provider.resize_mode & RESIZE_VERTICAL != 0,
        ),
    )
}

fn default_side(default: u32, min: u32) -> u32 {
    if default > 0 {
        default
    } else if min > 0 {
        min
    } else {
        110
    }
}

/// Where a new widget's window goes: its widget's default size, near the top left corner of
/// the desktop, stepped past the corners of the windows already placed so none hides
/// another.
pub fn default_placement(provider: &WidgetProvider, placed: &[Placement]) -> Placement {
    let (width_dp, height_dp) = clamp_size(
        provider,
        default_side(provider.default_width_dp, provider.min_width_dp),
        default_side(provider.default_height_dp, provider.min_height_dp),
    );
    let mut x = 64;
    let mut y = 64;
    while placed.iter().any(|p| p.x == x && p.y == y) {
        x += 48;
        y += 48;
        if y > 1024 {
            break;
        }
    }
    Placement {
        x,
        y,
        width_dp,
        height_dp,
        resized: false,
        stack: None,
    }
}

/// How far, in dp, a size a window reports may be from the one it was given and still be that
/// size: a size in dp comes back from the window's whole pixels rounded, at most 1 dp off.
pub const SIZE_SLACK_DP: u32 = 1;

/// The placement `kept` becomes when its widget is described, as `provider`: within what the
/// widget allows now and, until the user chose its size, grown to the widget's default size.
/// Android describes a widget again with a larger default when the widget's content needs more
/// room than it was given, so its window grows until nothing of it is cut off. A window is
/// never shrunk to a smaller default, so it does not jump back and forth as Android restarts,
/// and a size the user chose is kept.
pub fn refreshed_placement(provider: &WidgetProvider, kept: Placement) -> Placement {
    let (width, height) = if kept.resized {
        (kept.width_dp, kept.height_dp)
    } else {
        (
            kept.width_dp.max(default_side(
                provider.default_width_dp,
                provider.min_width_dp,
            )),
            kept.height_dp.max(default_side(
                provider.default_height_dp,
                provider.min_height_dp,
            )),
        )
    };
    let (width_dp, height_dp) = clamp_size(provider, width, height);
    Placement {
        width_dp,
        height_dp,
        ..kept
    }
}

/// The placement a window reports, `asked` (already kept within what its widget allows), as
/// the service keeps it after `kept`: marked as sized by the user once its size is not the one
/// it was given, so the window keeps that size from then on.
pub fn reported_placement(kept: Option<Placement>, asked: Placement) -> Placement {
    let resized = match kept {
        Some(kept) => {
            kept.resized
                || kept.width_dp.abs_diff(asked.width_dp) > SIZE_SLACK_DP
                || kept.height_dp.abs_diff(asked.height_dp) > SIZE_SLACK_DP
        }
        None => false,
    };
    let (width_dp, height_dp) = match kept {
        // The window's own rounding of the size it was given changes nothing.
        Some(kept) if !resized => (kept.width_dp, kept.height_dp),
        _ => (asked.width_dp, asked.height_dp),
    };
    Placement {
        width_dp,
        height_dp,
        resized,
        ..asked
    }
}

impl WidgetProvider {
    pub fn to_control(&self) -> control::WidgetProvider {
        control::WidgetProvider {
            provider: self.provider.clone(),
            package_name: self.package_name.clone(),
            label: self.label.clone(),
            preview_png: self.preview_png.clone(),
            min_width_dp: self.min_width_dp,
            min_height_dp: self.min_height_dp,
            default_width_dp: self.default_width_dp,
            default_height_dp: self.default_height_dp,
            max_width_dp: self.max_width_dp,
            max_height_dp: self.max_height_dp,
            resize_mode: self.resize_mode,
            needs_configuration: self.needs_configuration,
            app_label: self.app_label.clone(),
            reconfigurable: self.reconfigurable,
        }
    }
}

/// Where each user's widget windows are, kept by the service.
pub trait WidgetPlacements: Send + Sync {
    /// The placements of `user`, by widget ID.
    fn all(&self, user: &str) -> Result<BTreeMap<i32, Placement>, String>;
    /// Remembers where the widget's window is.
    fn set(&self, user: &str, widget_id: i32, placement: Placement) -> Result<(), String>;
    /// Forgets the widget.
    fn remove(&self, user: &str, widget_id: i32) -> Result<(), String>;
    /// Remembers `placement` for a widget that has none yet, and returns the one kept: a
    /// placement another request kept meanwhile (as a widget stack's) is never replaced by a
    /// new widget's first place.
    fn set_new(
        &self,
        user: &str,
        widget_id: i32,
        placement: Placement,
    ) -> Result<Placement, String> {
        if let Some(kept) = self.all(user)?.get(&widget_id) {
            return Ok(*kept);
        }
        self.set(user, widget_id, placement)?;
        Ok(placement)
    }
    /// Changes the placements of `user` in one step, and returns those kept after it. `change`
    /// is given the placements kept now and returns those to keep (`Some`) and the widgets to
    /// forget (`None`). No other read or change of `user`'s placements comes between, so a
    /// change decided from what it reads (a widget stack's) is made on what is kept, and
    /// nothing reads some of its placements kept and the rest not: a stack read half made is
    /// a stack of one, which reading makes a plain widget again. `change` must not use this
    /// store.
    fn update(
        &self,
        user: &str,
        change: &mut dyn FnMut(&BTreeMap<i32, Placement>) -> PlacementChanges,
    ) -> Result<BTreeMap<i32, Placement>, String>;
}

/// Changes to the placements of a user's widgets: one to keep, or `None` to forget the widget.
pub type PlacementChanges = BTreeMap<i32, Option<Placement>>;

/// `all` with `changes` made, or why they cannot be kept: they would place more than
/// [`MAX_WIDGETS`] widgets.
fn with_changes(
    all: &BTreeMap<i32, Placement>,
    changes: PlacementChanges,
) -> Result<BTreeMap<i32, Placement>, String> {
    let mut next = all.clone();
    for (widget_id, placement) in changes {
        match placement {
            Some(placement) => {
                next.insert(widget_id, placement);
            }
            None => {
                next.remove(&widget_id);
            }
        }
    }
    if next.len() > MAX_WIDGETS && next.len() > all.len() {
        return Err(format!("{MAX_WIDGETS} widgets are placed already"));
    }
    Ok(next)
}

/// The placements in a JSON file per user in the service's own folder, beside the user's
/// settings.
pub struct FileWidgetPlacements {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl FileWidgetPlacements {
    /// Keeps the placements in `dir`, the folder the settings are kept in.
    pub fn new(dir: impl Into<PathBuf>) -> FileWidgetPlacements {
        FileWidgetPlacements {
            dir: dir.into(),
            lock: Mutex::new(()),
        }
    }

    fn file(&self, user: &str) -> Result<PathBuf, String> {
        Ok(self
            .dir
            .join("users")
            .join(format!("{}.widgets.json", user_file_stem(user)?)))
    }

    fn read(&self, user: &str) -> Result<BTreeMap<i32, Placement>, String> {
        let stored: Option<BTreeMap<String, Placement>> = read_json(&self.file(user)?)?;
        Ok(stored
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(id, placement)| id.parse().ok().map(|id| (id, placement)))
            .collect())
    }

    fn write(&self, user: &str, all: &BTreeMap<i32, Placement>) -> Result<(), String> {
        let stored: BTreeMap<String, Placement> = all
            .iter()
            .map(|(id, placement)| (id.to_string(), *placement))
            .collect();
        write_json(&self.file(user)?, &stored)
    }
}

impl WidgetPlacements for FileWidgetPlacements {
    fn all(&self, user: &str) -> Result<BTreeMap<i32, Placement>, String> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.read(user)
    }

    fn set(&self, user: &str, widget_id: i32, placement: Placement) -> Result<(), String> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        // A broken file is replaced rather than keeping every placement from being saved.
        let mut all = self.read(user).unwrap_or_default();
        if all.get(&widget_id) == Some(&placement) {
            return Ok(());
        }
        if !all.contains_key(&widget_id) && all.len() >= MAX_WIDGETS {
            return Err(format!("{MAX_WIDGETS} widgets are placed already"));
        }
        all.insert(widget_id, placement);
        self.write(user, &all)
    }

    fn remove(&self, user: &str, widget_id: i32) -> Result<(), String> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.read(user).unwrap_or_default();
        if all.remove(&widget_id).is_none() {
            return Ok(());
        }
        self.write(user, &all)
    }

    fn set_new(
        &self,
        user: &str,
        widget_id: i32,
        placement: Placement,
    ) -> Result<Placement, String> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut all = self.read(user).unwrap_or_default();
        if let Some(kept) = all.get(&widget_id) {
            return Ok(*kept);
        }
        if all.len() >= MAX_WIDGETS {
            return Err(format!("{MAX_WIDGETS} widgets are placed already"));
        }
        all.insert(widget_id, placement);
        self.write(user, &all)?;
        Ok(placement)
    }

    fn update(
        &self,
        user: &str,
        change: &mut dyn FnMut(&BTreeMap<i32, Placement>) -> PlacementChanges,
    ) -> Result<BTreeMap<i32, Placement>, String> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        // A broken file is read as empty. A change replaces it, rather than keeping every
        // placement from being saved; one that changes nothing reports it.
        let (all, broken) = match self.read(user) {
            Ok(all) => (all, None),
            Err(why) => (BTreeMap::new(), Some(why)),
        };
        let changes = change(&all);
        if changes.is_empty() {
            return match broken {
                Some(why) => Err(why),
                None => Ok(all),
            };
        }
        let next = with_changes(&all, changes)?;
        if next != all || broken.is_some() {
            self.write(user, &next)?;
        }
        Ok(next)
    }
}

/// Placements kept in memory, for tests and for a service that keeps no folder.
#[derive(Default)]
pub struct MemoryWidgetPlacements {
    users: Mutex<HashMap<String, BTreeMap<i32, Placement>>>,
}

impl WidgetPlacements for MemoryWidgetPlacements {
    fn all(&self, user: &str) -> Result<BTreeMap<i32, Placement>, String> {
        Ok(self
            .users
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(user)
            .cloned()
            .unwrap_or_default())
    }

    fn set(&self, user: &str, widget_id: i32, placement: Placement) -> Result<(), String> {
        let mut users = self.users.lock().unwrap_or_else(|e| e.into_inner());
        let all = users.entry(user.to_string()).or_default();
        if !all.contains_key(&widget_id) && all.len() >= MAX_WIDGETS {
            return Err(format!("{MAX_WIDGETS} widgets are placed already"));
        }
        all.insert(widget_id, placement);
        Ok(())
    }

    fn remove(&self, user: &str, widget_id: i32) -> Result<(), String> {
        if let Some(all) = self
            .users
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(user)
        {
            all.remove(&widget_id);
        }
        Ok(())
    }

    fn set_new(
        &self,
        user: &str,
        widget_id: i32,
        placement: Placement,
    ) -> Result<Placement, String> {
        let mut users = self.users.lock().unwrap_or_else(|e| e.into_inner());
        let all = users.entry(user.to_string()).or_default();
        if let Some(kept) = all.get(&widget_id) {
            return Ok(*kept);
        }
        if all.len() >= MAX_WIDGETS {
            return Err(format!("{MAX_WIDGETS} widgets are placed already"));
        }
        all.insert(widget_id, placement);
        Ok(placement)
    }

    fn update(
        &self,
        user: &str,
        change: &mut dyn FnMut(&BTreeMap<i32, Placement>) -> PlacementChanges,
    ) -> Result<BTreeMap<i32, Placement>, String> {
        let mut users = self.users.lock().unwrap_or_else(|e| e.into_inner());
        let all = users.entry(user.to_string()).or_default();
        let changes = change(all);
        if !changes.is_empty() {
            *all = with_changes(all, changes)?;
        }
        Ok(all.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock() -> control::WidgetProvider {
        control::WidgetProvider {
            provider: "com.example.clock/.ClockWidget".into(),
            package_name: "com.example.clock".into(),
            label: "Clock".into(),
            preview_png: b"\x89PNG....".to_vec(),
            min_width_dp: 110,
            min_height_dp: 40,
            default_width_dp: 180,
            default_height_dp: 110,
            max_width_dp: 0,
            max_height_dp: 0,
            resize_mode: 3,
            needs_configuration: false,
            app_label: "Clock App".into(),
            reconfigurable: false,
        }
    }

    #[test]
    fn fr12_a_window_size_comes_to_dp_at_its_monitors_density() {
        assert_eq!(dp_of(360, 240), 240);
        assert_eq!(dp_of(220, 240), 147);
        assert_eq!(dp_of(180, 160), 180);
        assert_eq!(dp_of(180, 0), 222, "0 is the density at 100%, 130");
        assert_eq!(dp_of(1, 640), 1);
        assert_eq!(dp_of(0, 240), 0);
        assert_eq!(px_of(180, 240), 270);
        let size = WidgetSize::of_pixels(450, 275, 200);
        assert_eq!((size.width_dp, size.height_dp), (360, 220));
        let size = WidgetSize::of_pixels(0, 99_999, 0);
        assert_eq!(
            (size.width, size.height, size.density_dpi),
            (1, MAX_SIDE, 130)
        );
    }

    #[test]
    fn fr12_a_widget_description_is_checked_and_bounded() {
        let provider = checked_provider(clock()).unwrap();
        assert_eq!(provider.label, "Clock");
        assert_eq!(provider.app_label, "Clock App");
        assert_eq!(provider.preview_png, b"\x89PNG....");
        let big = checked_provider(control::WidgetProvider {
            label: "x".repeat(10_000),
            app_label: "y".repeat(10_000),
            preview_png: [b"\x89PNG".to_vec(), vec![0; MAX_PREVIEW_BYTES]].concat(),
            default_width_dp: u32::MAX,
            resize_mode: 0xff,
            ..clock()
        })
        .unwrap();
        assert_eq!(big.label.chars().count(), MAX_LABEL_CHARS);
        assert_eq!(big.app_label.chars().count(), MAX_LABEL_CHARS);
        assert!(big.preview_png.is_empty());
        assert_eq!(big.default_width_dp, MAX_SIDE);
        assert_eq!(big.resize_mode, 3);
        let gif = checked_provider(control::WidgetProvider {
            preview_png: b"GIF89a".to_vec(),
            ..clock()
        })
        .unwrap();
        assert!(gif.preview_png.is_empty());
    }

    fn offered(provider: &str, label: &str, app_label: &str) -> WidgetProvider {
        let package = provider.split_once('/').unwrap().0;
        WidgetProvider {
            provider: provider.into(),
            package_name: package.into(),
            label: label.into(),
            app_label: app_label.into(),
            preview_png: Vec::new(),
            ..checked_provider(clock()).unwrap()
        }
    }

    #[test]
    fn fr12_the_gallery_groups_the_widgets_by_app_in_name_order() {
        let providers = vec![
            offered(
                "com.appslab.widgets/.Battery",
                "battery",
                "Material You Widgets",
            ),
            offered("com.example.clock/.Digital", "Digital clock", "Clock"),
            offered(
                "com.appslab.widgets/.Weather",
                "Weather",
                "Material You Widgets",
            ),
            offered("com.example.clock/.Analog", "Analog clock", ""),
            offered(
                "com.appslab.widgets/.Alarm",
                "Alarm",
                "Material You Widgets",
            ),
            offered("org.nameless/.Note", "Note", ""),
        ];
        let icons = vec![AppIcon {
            package_name: "com.example.clock".into(),
            png: b"\x89PNGclock".to_vec(),
        }];
        let apps = group_by_app(&providers, &icons);
        // One entry per app, by name ignoring case; an app that gives no name goes by its
        // package.
        let names: Vec<&str> = apps.iter().map(|app| app.app_label.as_str()).collect();
        assert_eq!(names, ["Clock", "Material You Widgets", "org.nameless"]);
        // Each app's widgets in label order, ignoring case, and none is lost.
        let labels: Vec<&str> = apps[1].widgets.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["Alarm", "battery", "Weather"]);
        let clocks: Vec<&str> = apps[0].widgets.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(clocks, ["Analog clock", "Digital clock"]);
        assert_eq!(
            apps.iter().map(|app| app.widgets.len()).sum::<usize>(),
            providers.len()
        );
        // The app's icon comes from the icons Android sent, once per app.
        assert_eq!(apps[0].icon_png, b"\x89PNGclock");
        assert!(apps[1].icon_png.is_empty());
        assert!(group_by_app(&[], &icons).is_empty());
    }

    #[test]
    fn fr12_a_preview_request_asks_each_widget_once_and_answers_in_its_order() {
        let asked: Vec<String> = [
            "com.a/.One",
            "not a provider",
            "com.a/.Two",
            "com.a/.One",
            "com.b/.Three",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let wanted = previews_to_ask(&asked);
        assert_eq!(wanted, ["com.a/.One", "com.a/.Two", "com.b/.Three"]);
        let many: Vec<String> = (0..200).map(|i| format!("com.a/.W{i}")).collect();
        assert_eq!(previews_to_ask(&many).len(), MAX_PREVIEWS_ASKED);
        let drawn = |provider: &str, source| WidgetPreview {
            provider: provider.into(),
            png: b"\x89PNG".to_vec(),
            source,
        };
        let answered = previews_in_asked_order(
            &wanted,
            vec![
                drawn("com.b/.Three", PreviewSource::Icon),
                drawn("com.x/.NotAsked", PreviewSource::Image),
                drawn("com.a/.One", PreviewSource::Layout),
                drawn("com.a/.One", PreviewSource::Icon),
            ],
        );
        let got: Vec<(&str, PreviewSource)> = answered
            .iter()
            .map(|p| (p.provider.as_str(), p.source))
            .collect();
        assert_eq!(
            got,
            [
                ("com.a/.One", PreviewSource::Layout),
                ("com.b/.Three", PreviewSource::Icon)
            ]
        );
    }

    #[test]
    fn fr12_a_drawn_preview_is_checked_and_says_where_it_came_from() {
        let preview = |png: Vec<u8>, source: i32| control::WidgetPreview {
            provider: "com.appslab.widgets/.Battery".into(),
            preview_png: png,
            source,
        };
        let layout = checked_preview(preview(b"\x89PNG".to_vec(), 1)).unwrap();
        assert_eq!(layout.source, PreviewSource::Layout);
        assert_eq!(layout.source.name(), "layout");
        assert_eq!(PreviewSource::from_wire(2), PreviewSource::Image);
        assert_eq!(PreviewSource::from_wire(3), PreviewSource::Icon);
        assert_eq!(PreviewSource::from_wire(99), PreviewSource::None);
        for source in [
            PreviewSource::Layout,
            PreviewSource::Image,
            PreviewSource::Icon,
        ] {
            assert_eq!(PreviewSource::from_wire(source.to_wire()), source);
        }
        // Too large, or not a PNG: no image, and so no source.
        let big = [b"\x89PNG".to_vec(), vec![0; MAX_PREVIEW_BYTES]].concat();
        let dropped = checked_preview(preview(big, 1)).unwrap();
        assert!(dropped.png.is_empty());
        assert_eq!(dropped.source, PreviewSource::None);
        assert!(checked_preview(preview(b"GIF89a".to_vec(), 2))
            .unwrap()
            .png
            .is_empty());
        assert!(checked_preview(control::WidgetPreview {
            provider: "nothing".into(),
            ..preview(b"\x89PNG".to_vec(), 1)
        })
        .is_err());
        assert!(checked_app_icon(control::WidgetAppIcon {
            package_name: "com.example.clock".into(),
            icon_png: b"\x89PNG".to_vec(),
        })
        .is_ok());
        assert!(checked_app_icon(control::WidgetAppIcon {
            package_name: "../x".into(),
            icon_png: b"\x89PNG".to_vec(),
        })
        .is_err());
    }

    #[test]
    fn fr12_a_widget_says_whether_it_can_be_set_up_again() {
        let plain = checked_provider(clock()).unwrap();
        assert!(!plain.reconfigurable);
        assert!(!plain.to_control().reconfigurable);
        let settable = checked_provider(control::WidgetProvider {
            reconfigurable: true,
            ..clock()
        })
        .unwrap();
        assert!(settable.reconfigurable);
        assert!(settable.to_control().reconfigurable);
    }

    #[test]
    fn nfr5_a_widget_that_names_no_component_is_refused() {
        for bad in ["", "com.example", "/x", "a/", "a/b/c", "a/b c", "a/b\n"] {
            assert!(
                checked_provider(control::WidgetProvider {
                    provider: bad.into(),
                    ..clock()
                })
                .is_err(),
                "{bad:?}"
            );
        }
        assert!(valid_provider_name("com.example/com.example.Clock$Widget"));
        assert!(!valid_provider_name(&format!(
            "a/{}",
            "b".repeat(MAX_PROVIDER_BYTES)
        )));
    }

    #[test]
    fn nfr5_a_frame_that_is_not_a_bounded_png_is_dropped() {
        let frame = |png: Vec<u8>, width, height| control::WidgetFrame {
            widget_id: 1,
            width,
            height,
            png,
        };
        assert!(checked_frame(frame(b"\x89PNG".to_vec(), 2, 1)).is_ok());
        assert!(checked_frame(frame(b"GIF89a".to_vec(), 2, 1)).is_err());
        assert!(checked_frame(frame(Vec::new(), 2, 1)).is_err());
        assert!(checked_frame(frame(b"\x89PNG".to_vec(), 0, 1)).is_err());
        assert!(checked_frame(frame(b"\x89PNG".to_vec(), 2, MAX_SIDE + 1)).is_err());
        let big = [b"\x89PNG".to_vec(), vec![0; MAX_FRAME_BYTES]].concat();
        assert!(checked_frame(frame(big, 2, 1)).is_err());
    }

    #[test]
    fn fr12_a_size_stays_within_what_the_widget_allows() {
        let provider = checked_provider(clock()).unwrap();
        assert_eq!(clamp_size(&provider, 300, 200), (300, 200));
        assert_eq!(clamp_size(&provider, 10, 10), (110, MIN_SIDE_DP));
        let fixed = WidgetProvider {
            resize_mode: RESIZE_VERTICAL,
            max_height_dp: 150,
            ..provider.clone()
        };
        assert_eq!(clamp_size(&fixed, 300, 400), (180, 150));
        let nothing = WidgetProvider::default();
        assert_eq!(clamp_size(&nothing, 500, 500), (110, 110));
    }

    #[test]
    fn fr12_new_widgets_are_placed_apart() {
        let provider = checked_provider(clock()).unwrap();
        let first = default_placement(&provider, &[]);
        assert_eq!(
            first,
            Placement {
                x: 64,
                y: 64,
                width_dp: 180,
                height_dp: 110,
                resized: false,
                stack: None,
            }
        );
        let second = default_placement(&provider, &[first]);
        assert_eq!((second.x, second.y), (112, 112));
    }

    /// A 5 by 2 music widget whose app says it is 369 by 110 dp at least, resized only across.
    fn music(default_height_dp: u32) -> WidgetProvider {
        checked_provider(control::WidgetProvider {
            provider: "com.example.music/.Widget5x2".into(),
            min_width_dp: 369,
            min_height_dp: 110,
            default_width_dp: 369,
            default_height_dp,
            resize_mode: RESIZE_HORIZONTAL,
            ..clock()
        })
        .unwrap()
    }

    #[test]
    fn fr12_a_widget_whose_content_needs_more_than_its_minimum_gets_a_window_that_fits() {
        // Placed at the bare minimum, as before: its last row was cut off.
        let kept = Placement {
            x: 40,
            y: 50,
            width_dp: 369,
            height_dp: 110,
            resized: false,
            stack: None,
        };
        // Android describes it again with a default that holds its content.
        let grown = refreshed_placement(&music(168), kept);
        assert_eq!((grown.width_dp, grown.height_dp), (369, 168));
        assert_eq!((grown.x, grown.y), (40, 50), "it stays where it is");
        assert!(!grown.resized);
        // Along a side the user may resize, a smaller default later never shrinks it back;
        // along one they may not, it is the widget's default, which Android keeps.
        let resizable = WidgetProvider {
            resize_mode: RESIZE_HORIZONTAL | RESIZE_VERTICAL,
            ..music(132)
        };
        assert_eq!(refreshed_placement(&resizable, grown), grown);
        assert_eq!(refreshed_placement(&music(168), grown), grown);
        // The window reports the size it was given, a dp off from its rounding: still the
        // widget's own size, which keeps following the widget.
        let reported = reported_placement(
            Some(grown),
            Placement {
                height_dp: 167,
                x: 70,
                ..grown
            },
        );
        assert_eq!(
            (reported.width_dp, reported.height_dp, reported.x),
            (369, 168, 70)
        );
        assert!(!reported.resized);
    }

    #[test]
    fn fr12_a_widget_window_keeps_the_size_the_user_chose() {
        let provider = WidgetProvider {
            resize_mode: RESIZE_HORIZONTAL | RESIZE_VERTICAL,
            ..music(132)
        };
        let kept = Placement {
            x: 0,
            y: 0,
            width_dp: 369,
            height_dp: 132,
            resized: false,
            stack: None,
        };
        // The user makes it wider and shorter.
        let chosen = reported_placement(
            Some(kept),
            Placement {
                width_dp: 420,
                height_dp: 120,
                ..kept
            },
        );
        assert!(chosen.resized);
        assert_eq!((chosen.width_dp, chosen.height_dp), (420, 120));
        // Android's larger default no longer moves it, and it stays sized by the user.
        let described = WidgetProvider {
            default_height_dp: 168,
            ..provider.clone()
        };
        assert_eq!(refreshed_placement(&described, chosen), chosen);
        let moved = reported_placement(Some(chosen), Placement { x: 9, ..chosen });
        assert!(moved.resized);
        // Still kept within what the widget allows.
        let narrow = WidgetProvider {
            min_width_dp: 450,
            ..described
        };
        assert_eq!(refreshed_placement(&narrow, chosen).width_dp, 450);
        // The flag is the service's own: a placement without it reads as not sized.
        let read: Placement =
            serde_json::from_str(r#"{"x":1,"y":2,"width_dp":3,"height_dp":4}"#).unwrap();
        assert!(!read.resized);
        assert!(!serde_json::to_string(&kept).unwrap().contains("resized"));
        assert!(serde_json::to_string(&chosen)
            .unwrap()
            .contains("\"resized\":true"));
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dsa-widgets-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn fr12_placements_are_kept_per_user_across_restarts() {
        let dir = scratch("kept");
        let store = FileWidgetPlacements::new(&dir);
        let here = Placement {
            x: -100,
            y: 40,
            width_dp: 200,
            height_dp: 120,
            resized: false,
            stack: None,
        };
        store.set("uid:1000", 12, here).unwrap();
        store.set("uid:1000", 15, Placement::default()).unwrap();
        let again = FileWidgetPlacements::new(&dir);
        assert_eq!(again.all("uid:1000").unwrap().get(&12), Some(&here));
        assert!(again.all("uid:1001").unwrap().is_empty());
        again.remove("uid:1000", 12).unwrap();
        let left = FileWidgetPlacements::new(&dir).all("uid:1000").unwrap();
        assert_eq!(left.keys().copied().collect::<Vec<_>>(), vec![15]);
        assert!(store.all("../x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr12_placements_saved_by_1_1_0_load_unchanged() {
        // A file as DSA 1.1.0 wrote it: no stacks, one size the user chose.
        let dir = scratch("migrate");
        std::fs::create_dir_all(dir.join("users")).unwrap();
        let saved = r#"{"12":{"x":64,"y":64,"width_dp":180,"height_dp":110},"15":{"x":-40,"y":300,"width_dp":369,"height_dp":168,"resized":true}}"#;
        std::fs::write(dir.join("users").join("uid_1000.widgets.json"), saved).unwrap();
        let store = FileWidgetPlacements::new(&dir);
        let read = store.all("uid:1000").unwrap();
        assert_eq!(
            read.get(&12),
            Some(&Placement {
                x: 64,
                y: 64,
                width_dp: 180,
                height_dp: 110,
                resized: false,
                stack: None,
            })
        );
        assert!(read[&15].resized);
        assert_eq!(read[&15].stack, None);
        assert!(read.values().all(crate::widget_stacks::is_drawn));
        // Written again, a widget in no stack has no stack in the file, as before.
        store.set("uid:1000", 12, read[&12]).unwrap();
        store
            .set("uid:1000", 16, Placement { x: 1, ..read[&12] })
            .unwrap();
        let text =
            std::fs::read_to_string(dir.join("users").join("uid_1000.widgets.json")).unwrap();
        assert!(!text.contains("stack"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fr12_widget_stacks_their_order_and_the_widget_shown_survive_a_restart() {
        use crate::widget_stacks::{arrange, dots, is_drawn, members, StackChange};
        let dir = scratch("stacks");
        let store = FileWidgetPlacements::new(&dir);
        let user = "uid:1000";
        let flexible = WidgetProvider {
            resize_mode: RESIZE_HORIZONTAL | RESIZE_VERTICAL,
            min_width_dp: 60,
            min_height_dp: 60,
            ..WidgetProvider::default()
        };
        let providers: BTreeMap<i32, WidgetProvider> =
            (1..=3).map(|id| (id, flexible.clone())).collect();
        for (id, x) in [(1, 100), (2, 400), (3, 700)] {
            store
                .set(
                    user,
                    id,
                    Placement {
                        x,
                        y: 100,
                        width_dp: 200,
                        height_dp: 120,
                        resized: false,
                        stack: None,
                    },
                )
                .unwrap();
        }
        let save = |change: BTreeMap<i32, Placement>| {
            for (id, placement) in change {
                store.set(user, id, placement).unwrap();
            }
        };
        let all = store.all(user).unwrap();
        save(arrange(&all, &providers, 2, StackChange::Join { onto: 1 }).unwrap());
        let all = store.all(user).unwrap();
        save(arrange(&all, &providers, 3, StackChange::Join { onto: 1 }).unwrap());
        let all = store.all(user).unwrap();
        save(arrange(&all, &providers, 3, StackChange::Move { to: 0 }).unwrap());
        let all = store.all(user).unwrap();
        save(arrange(&all, &providers, 2, StackChange::Show).unwrap());
        // The service starts again and reads the file afresh.
        let again = FileWidgetPlacements::new(&dir).all(user).unwrap();
        let id = again[&1].stack.unwrap().id;
        assert_eq!(members(&again, id), vec![3, 1, 2]);
        assert!(is_drawn(&again[&2]));
        assert!(!is_drawn(&again[&1]) && !is_drawn(&again[&3]));
        assert_eq!(dots(&again, 1), Some((3, 2)));
        assert!(again
            .values()
            .all(|p| (p.x, p.y, p.width_dp, p.height_dp) == (100, 100, 200, 120)));
        // Taken out and broken up, the stack is gone after a restart too.
        save(arrange(&again, &providers, 3, StackChange::TakeOut).unwrap());
        let all = FileWidgetPlacements::new(&dir).all(user).unwrap();
        assert_eq!(all[&3].stack, None);
        save(arrange(&all, &providers, 1, StackChange::Break).unwrap());
        let all = FileWidgetPlacements::new(&dir).all(user).unwrap();
        assert!(all.values().all(|p| p.stack.is_none()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_a_broken_placements_file_is_reported_and_then_replaced() {
        let dir = scratch("broken");
        std::fs::create_dir_all(dir.join("users")).unwrap();
        std::fs::write(dir.join("users").join("uid_1000.widgets.json"), "{").unwrap();
        let store = FileWidgetPlacements::new(&dir);
        assert!(store.all("uid:1000").is_err());
        store.set("uid:1000", 3, Placement::default()).unwrap();
        assert_eq!(store.all("uid:1000").unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nfr5_the_placements_kept_are_bounded() {
        let store = MemoryWidgetPlacements::default();
        for id in 0..MAX_WIDGETS as i32 {
            store.set("u", id, Placement::default()).unwrap();
        }
        assert!(store.set("u", 9999, Placement::default()).is_err());
        assert!(store
            .set(
                "u",
                0,
                Placement {
                    x: 1,
                    ..Placement::default()
                }
            )
            .is_ok());
    }
}
