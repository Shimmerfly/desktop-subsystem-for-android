//! Windows 11 (Fluent) drawing for the window manager's own surfaces: the widgets' menu and
//! the border and handles of a widget being edited.
//!
//! The colors are WinUI 3's theme resources (`TextFillColorPrimary`,
//! `SubtleFillColorSecondary`, `DividerStrokeColorDefault` and the rest), in the theme the
//! user picked for apps, so the menu looks as a WinUI app's would. Under a high
//! contrast theme they take the theme's system colors instead, as WinUI does.
//!
//! Everything is drawn on a small canvas of premultiplied BGRA pixels ([`Canvas`]), the
//! format a layered window and a DWM surface both take. Shapes are anti-aliased by their
//! distance to the pixel's centre. Text and Segoe Fluent Icons glyphs are laid out by
//! DirectWrite and rasterized by Direct2D into coverage masks ([`text`]), and blended in the
//! color they are drawn in.

/// A color as `0xAARRGGBB`, with straight (not premultiplied) alpha.
pub type Argb = u32;

/// The Windows build from which DWM draws a system backdrop (`DWMWA_SYSTEMBACKDROP_TYPE`):
/// Windows 11 22H2.
pub const BACKDROP_BUILD: u32 = 22621;

/// The Windows build from which DWM rounds a window's corners on request
/// (`DWMWA_WINDOW_CORNER_PREFERENCE`): Windows 11.
pub const ROUNDED_BUILD: u32 = 22000;

/// Windows' default accent color, for when the user's cannot be read.
pub const DEFAULT_ACCENT: Argb = 0xFF00_78D4;

/// The Segoe Fluent Icons glyphs the surfaces draw (Segoe MDL2 Assets has them at the same
/// code points).
pub mod glyph {
    /// "CheckMark": the chosen item of a menu.
    pub const CHECK: char = '\u{E73E}';
    /// "ChevronRight": an item that opens a submenu.
    pub const CHEVRON_RIGHT: char = '\u{E76C}';
    /// "ChevronRightMed": the chevron of a WinUI `MenuFlyoutSubItem` (`SubItemChevron`).
    pub const CHEVRON_RIGHT_MED: char = '\u{E974}';
    /// "FullScreen": arrows out to the four corners, for resizing.
    pub const RESIZE: char = '\u{E740}';
    /// "Unpin": taking something off where it was put.
    pub const UNPIN: char = '\u{E77A}';
    /// "Setting": a gear, for an item's own settings.
    pub const SETTINGS: char = '\u{E713}';
    /// "Delete": a trash can, for taking something away.
    pub const DELETE: char = '\u{E74D}';
    /// "Info": an "i" in a circle, for something's information.
    pub const INFO: char = '\u{E946}';
    /// "Play": a triangle pointing right.
    pub const PLAY: char = '\u{E768}';
    /// "Pause": two bars.
    pub const PAUSE: char = '\u{E769}';
    /// "Previous": a bar and a triangle pointing left, to the track before.
    pub const PREVIOUS: char = '\u{E892}';
    /// "Next": a triangle pointing right and a bar, to the track after.
    pub const NEXT: char = '\u{E893}';
    /// "OpenInNewWindow": a window with an arrow out of it, for opening an app.
    pub const OPEN_WINDOW: char = '\u{E8A7}';
    /// "Stop": a square.
    pub const STOP: char = '\u{E71A}';
    /// "Move": arrows out to the four sides, for moving with the keyboard.
    pub const MOVE: char = '\u{E7C2}';
    /// "AddTo": a plus in a square, for adding to a widget stack.
    pub const ADD_TO: char = '\u{ECC8}';
    /// "Edit": a pencil, for changing a widget stack.
    pub const EDIT: char = '\u{E70F}';
    /// "ChevronLeft": a step back, for moving something earlier.
    pub const CHEVRON_LEFT: char = '\u{E76B}';
    /// "Remove": a minus, for taking one thing out of a group.
    pub const REMOVE: char = '\u{E738}';
    /// "ViewAll": four squares, for spreading a group out.
    pub const VIEW_ALL: char = '\u{E8A9}';
}

/// The system colors of a high contrast theme that a menu and a button are drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HighContrast {
    pub window: Argb,
    pub text: Argb,
    pub highlight: Argb,
    pub highlight_text: Argb,
    pub gray_text: Argb,
}

/// The shades of the user's accent color that WinUI draws accented glyphs in:
/// `AccentLight2` on a dark theme and `AccentDark1` on a light one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentShades {
    pub light2: Argb,
    pub base: Argb,
    pub dark1: Argb,
}

impl AccentShades {
    /// The shades from Explorer's `AccentPalette`: eight colors of four bytes (red, green,
    /// blue, unused), from `AccentLight3` to `AccentDark3`. None when it is too short.
    pub fn from_palette(bytes: &[u8]) -> Option<AccentShades> {
        if bytes.len() < 28 {
            return None;
        }
        let at = |index: usize| {
            let p = &bytes[index * 4..index * 4 + 3];
            0xFF00_0000 | (u32::from(p[0]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[2])
        };
        Some(AccentShades {
            light2: at(1),
            base: at(3),
            dark1: at(4),
        })
    }

    /// Shades made from the accent alone, when the palette cannot be read: lighter towards
    /// white and darker towards black, as the palette's are.
    pub fn from_accent(accent: Argb) -> AccentShades {
        AccentShades {
            light2: mix(accent, 0xFFFF_FFFF, 0.55),
            base: accent | 0xFF00_0000,
            dark1: mix(accent, 0xFF00_0000, 0.2),
        }
    }
}

/// `from` moved `amount` (0 to 1) of the way to `to`, opaque.
fn mix(from: Argb, to: Argb, amount: f32) -> Argb {
    let channel = |shift: u32| {
        let a = ((from >> shift) & 0xff) as f32;
        let b = ((to >> shift) & 0xff) as f32;
        ((a + (b - a) * amount).round().clamp(0.0, 255.0) as u32) << shift
    };
    0xFF00_0000 | channel(16) | channel(8) | channel(0)
}

/// What a surface is drawn on behind its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backdrop {
    /// DWM's transient window backdrop (Desktop Acrylic), which the content is drawn over
    /// with see-through pixels.
    Acrylic,
    /// An opaque fill: Windows 10, transparency effects turned off, or high contrast.
    Solid,
}

/// The parts of the user's settings the Fluent surfaces follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// Whether apps use the dark theme (`AppsUseLightTheme` is 0).
    pub dark: bool,
    /// Whether transparency effects are on (`EnableTransparency`).
    pub transparency: bool,
    /// The high contrast theme's colors while one is on.
    pub high_contrast: Option<HighContrast>,
    pub accent: AccentShades,
    /// The Windows build number, 0 when unknown.
    pub build: u32,
}

impl Theme {
    /// The light theme of a Windows 11 22H2 with every effect on, which tests start from.
    pub fn light() -> Theme {
        Theme {
            dark: false,
            transparency: true,
            high_contrast: None,
            accent: AccentShades::from_accent(DEFAULT_ACCENT),
            build: BACKDROP_BUILD,
        }
    }

    /// What a flyout is drawn on: acrylic where DWM draws it and the user wants it, else a
    /// solid fill. A high contrast theme is always solid, as WinUI's is.
    pub fn backdrop(&self) -> Backdrop {
        if self.build >= BACKDROP_BUILD && self.transparency && self.high_contrast.is_none() {
            Backdrop::Acrylic
        } else {
            Backdrop::Solid
        }
    }

    /// Whether DWM rounds the corners of a window that asks.
    pub fn rounded(&self) -> bool {
        self.build >= ROUNDED_BUILD
    }
}

/// The colors a menu is drawn in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MenuPalette {
    /// What the menu is filled with: over acrylic, the layer that gives it WinUI's tint and
    /// lightness; else the acrylic's fallback color.
    pub background: Argb,
    /// The line around the menu, inside its edge.
    pub stroke: Argb,
    /// How thick that line is, in device-independent pixels.
    pub stroke_width: u32,
    /// Whether the menu's corners are rounded (by DWM, which the line follows).
    pub rounded: bool,
    pub text: Argb,
    /// An item's text while the pointer or the keyboard is on it.
    pub text_highlighted: Argb,
    /// An item's text while it is pressed.
    pub text_pressed: Argb,
    pub text_disabled: Argb,
    /// The rounded highlight behind the item the pointer or the keyboard is on.
    pub hover: Argb,
    /// The highlight behind a pressed item.
    pub pressed: Argb,
    pub separator: Argb,
    /// The check mark of the chosen item, and while its item is highlighted.
    pub check: Argb,
    pub check_highlighted: Argb,
    /// The chevron of an item that opens a submenu, and while that item is pressed.
    pub chevron: Argb,
    pub chevron_pressed: Argb,
    /// A keyboard accelerator's text, and while its item is highlighted.
    pub shortcut: Argb,
    pub shortcut_highlighted: Argb,
    /// The keyboard focus rectangle: its outer line and the inner one inside it.
    pub focus_outer: Argb,
    pub focus_inner: Argb,
}

/// An acrylic material's values, from WinUI's theme resources.
pub struct AcrylicValues {
    pub tint: Argb,
    pub tint_opacity: f64,
    pub luminosity_opacity: f64,
    pub fallback: Argb,
}

/// The acrylic a WinUI menu is drawn on. `MenuFlyoutPresenter` fills itself with
/// `DesktopAcrylicTransparentBrush` over its `MenuFlyoutSystemBackdrop`, which is
/// `AcrylicBackgroundFillColorDefaultBackdrop`: a `DesktopAcrylicBackdrop` with the values of
/// `AcrylicBackgroundFillColorDefaultBrush` (`AcrylicBrush_themeresources.xaml`), the same as
/// `AcrylicInAppFillColorDefaultBrush`.
pub fn menu_acrylic(dark: bool) -> AcrylicValues {
    if dark {
        AcrylicValues {
            tint: 0xFF2C_2C2C,
            tint_opacity: 0.15,
            luminosity_opacity: 0.96,
            fallback: 0xFF2C_2C2C,
        }
    } else {
        AcrylicValues {
            tint: 0xFFFC_FCFC,
            tint_opacity: 0.0,
            luminosity_opacity: 0.85,
            fallback: 0xFFF9_F9F9,
        }
    }
}

/// The shadow under a menu, in device-independent pixels: Fluent's `shadow16`, the elevation
/// Fluent gives menus and flyouts, a tight shadow (no offset, 2 px blur) and a wide one
/// (8 px down, 16 px blur), twice as dark on the dark theme. WinUI gives a flyout's
/// `ThemeShadow` no numbers to copy; these are what Fluent publishes for that elevation.
/// None under high contrast, whose themes draw no shadows.
pub fn menu_shadow(theme: &Theme) -> Option<[dsa_host_core::flyout::Shadow; 2]> {
    use dsa_host_core::flyout::Shadow;
    if theme.high_contrast.is_some() {
        return None;
    }
    let (tight, wide) = if theme.dark {
        (0x3D00_0000, 0x4700_0000)
    } else {
        (0x1F00_0000, 0x2400_0000)
    };
    Some([
        Shadow {
            offset_y: 0.0,
            blur: 2.0,
            color: tight,
        },
        Shadow {
            offset_y: 8.0,
            blur: 16.0,
            color: wide,
        },
    ])
}

/// How far a menu slides as it opens, in device-independent pixels. WinUI's resources give
/// its timing but not this distance, which its flyout code sets; this is a short slide of
/// the size Windows 11's menus make.
pub const MENU_SLIDE: u32 = 16;

/// How a menu comes in as it opens, at `dpi`: it slides over `ControlNormalAnimationDuration`
/// (250 ms) along `ControlFastOutSlowInKeySpline` (0,0,0,1) and fades in over
/// `ControlFasterAnimationDuration` (83 ms), WinUI's control timings.
pub fn menu_entrance(dpi: u32) -> dsa_host_core::flyout::Entrance {
    dsa_host_core::flyout::Entrance {
        slide_ms: 250,
        fade_ms: 83,
        distance: f64::from(dsa_host_core::widget_windows::px_of_dip(MENU_SLIDE, dpi)),
        spline: (0.0, 0.0, 0.0, 1.0),
    }
}

/// The menu's colors for `theme`: WinUI 3's `MenuFlyout` theme resources
/// (`MenuFlyout_themeresources.xaml`) and the colors they name
/// (`Common_themeresources_any.xaml`).
pub fn menu_palette(theme: &Theme) -> MenuPalette {
    if let Some(hc) = theme.high_contrast {
        // The HighContrast dictionary: system colors, and a two-pixel border
        // (`MenuFlyoutPresenterBorderThemeThickness`).
        return MenuPalette {
            background: hc.window | 0xFF00_0000,
            stroke: hc.text,
            stroke_width: 2,
            rounded: theme.rounded(),
            text: hc.text,
            text_highlighted: hc.highlight_text,
            text_pressed: hc.highlight_text,
            text_disabled: hc.gray_text,
            hover: hc.highlight,
            pressed: hc.highlight,
            separator: hc.text,
            check: hc.text,
            check_highlighted: hc.highlight_text,
            chevron: hc.text,
            chevron_pressed: hc.highlight_text,
            shortcut: hc.text,
            shortcut_highlighted: hc.highlight_text,
            focus_outer: hc.text,
            focus_inner: hc.window | 0xFF00_0000,
        };
    }
    let acrylic = menu_acrylic(theme.dark);
    let background = if theme.backdrop() == Backdrop::Acrylic {
        dsa_host_core::flyout::Acrylic {
            tint: acrylic.tint,
            tint_opacity: acrylic.tint_opacity,
            luminosity_opacity: acrylic.luminosity_opacity,
        }
        .overlay()
    } else {
        // Transparency effects off: the acrylic's FallbackColor, as WinUI draws it.
        acrylic.fallback
    };
    // TextFillColorPrimary, Secondary, Tertiary and Disabled.
    let (primary, secondary, tertiary, disabled) = if theme.dark {
        (0xFFFF_FFFF, 0xC5FF_FFFF, 0x87FF_FFFF, 0x5DFF_FFFF)
    } else {
        (0xE400_0000, 0x9E00_0000, 0x7200_0000, 0x5C00_0000)
    };
    let dark = theme.dark;
    let pick = |light: Argb, dark_value: Argb| if dark { dark_value } else { light };
    MenuPalette {
        background,
        // MenuFlyoutPresenterBorderBrush: SurfaceStrokeColorFlyout, one pixel.
        stroke: pick(0x0F00_0000, 0x3300_0000),
        stroke_width: 1,
        rounded: theme.rounded(),
        // MenuFlyoutItemForeground in every state but Disabled.
        text: primary,
        text_highlighted: primary,
        text_pressed: primary,
        text_disabled: disabled,
        // MenuFlyoutItemBackgroundPointerOver (SubtleFillColorSecondary) and Pressed
        // (SubtleFillColorTertiary).
        hover: pick(0x0900_0000, 0x0FFF_FFFF),
        pressed: pick(0x0600_0000, 0x0AFF_FFFF),
        // MenuFlyoutSeparatorBackground: DividerStrokeColorDefault.
        separator: pick(0x0F00_0000, 0x15FF_FFFF),
        // ToggleMenuFlyoutItem's CheckGlyph: MenuFlyoutSubItemChevron at rest, the item's
        // foreground under the pointer and pressed.
        check: secondary,
        check_highlighted: primary,
        // MenuFlyoutSubItemChevron, and MenuFlyoutSubItemChevronPressed.
        chevron: secondary,
        chevron_pressed: tertiary,
        // MenuFlyoutItemKeyboardAcceleratorTextForeground in every state but Disabled.
        shortcut: secondary,
        shortcut_highlighted: secondary,
        // FocusStrokeColorOuter and FocusStrokeColorInner.
        focus_outer: primary,
        focus_inner: pick(0xB3FF_FFFF, 0xB300_0000),
    }
}

/// How much of the pixel whose top left corner is (`px`, `py`) a rounded rectangle at (`x`,
/// `y`) of `w` by `h` with corners of `radius` covers, from 0 to 1. The edge is smoothed over
/// one pixel.
pub fn rounded_coverage(px: i32, py: i32, x: f32, y: f32, w: f32, h: f32, radius: f32) -> f32 {
    let radius = radius.clamp(0.0, (w.min(h) / 2.0).max(0.0));
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let qx = ((px as f32 + 0.5) - cx).abs() - (w / 2.0 - radius);
    let qy = ((py as f32 + 0.5) - cy).abs() - (h / 2.0 - radius);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let distance = outside + qx.max(qy).min(0.0) - radius;
    (0.5 - distance).clamp(0.0, 1.0)
}

/// Premultiplied BGRA pixels, `width` by `height`, top row first.
pub struct Canvas<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: &'a mut [u8],
}

impl Canvas<'_> {
    /// Sets every pixel to `color`.
    pub fn clear(&mut self, color: Argb) {
        let pixel = premultiplied(color, 1.0);
        for out in self.pixels.chunks_exact_mut(4) {
            out.copy_from_slice(&pixel);
        }
    }

    /// Lays `color` over the pixel at `x`, `y`, at `coverage` (0 to 1) of its alpha.
    pub fn blend(&mut self, x: usize, y: usize, color: Argb, coverage: f32) {
        if x >= self.width || y >= self.height || coverage <= 0.0 {
            return;
        }
        let source = premultiplied(color, coverage);
        let keep = 1.0 - f32::from(source[3]) / 255.0;
        let at = (y * self.width + x) * 4;
        for (index, value) in source.iter().enumerate() {
            let under = f32::from(self.pixels[at + index]);
            self.pixels[at + index] =
                (f32::from(*value) + under * keep).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// Fills a rectangle of whole pixels.
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Argb) {
        let (left, top) = (x.max(0), y.max(0));
        let right = (x + w).min(self.width as i32);
        let bottom = (y + h).min(self.height as i32);
        for py in top..bottom {
            for px in left..right {
                self.blend(px as usize, py as usize, color, 1.0);
            }
        }
    }

    /// Fills a rounded rectangle, smoothed along its edge.
    pub fn fill_rounded(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Argb) {
        let left = (x.floor() as i32).max(0);
        let top = (y.floor() as i32).max(0);
        let right = ((x + w).ceil() as i32).min(self.width as i32);
        let bottom = ((y + h).ceil() as i32).min(self.height as i32);
        for py in top..bottom {
            for px in left..right {
                let coverage = rounded_coverage(px, py, x, y, w, h, radius);
                self.blend(px as usize, py as usize, color, coverage);
            }
        }
    }

    /// Draws the inside edge, `thickness` wide, of a rounded rectangle.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        thickness: f32,
        color: Argb,
    ) {
        let left = (x.floor() as i32).max(0);
        let top = (y.floor() as i32).max(0);
        let right = ((x + w).ceil() as i32).min(self.width as i32);
        let bottom = ((y + h).ceil() as i32).min(self.height as i32);
        let t = thickness;
        for py in top..bottom {
            for px in left..right {
                let outer = rounded_coverage(px, py, x, y, w, h, radius);
                let inner = rounded_coverage(
                    px,
                    py,
                    x + t,
                    y + t,
                    w - 2.0 * t,
                    h - 2.0 * t,
                    (radius - t).max(0.0),
                );
                self.blend(px as usize, py as usize, color, (outer - inner).max(0.0));
            }
        }
    }

    /// Blends `color` through a coverage mask of `w` by `h` bytes placed at `x`, `y`, at
    /// `opacity` (0 to 1).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_mask(
        &mut self,
        x: i32,
        y: i32,
        w: usize,
        h: usize,
        mask: &[u8],
        color: Argb,
        opacity: f32,
    ) {
        for my in 0..h {
            for mx in 0..w {
                let Some(&cover) = mask.get(my * w + mx) else {
                    return;
                };
                if cover == 0 {
                    continue;
                }
                let (px, py) = (x + mx as i32, y + my as i32);
                if px < 0 || py < 0 {
                    continue;
                }
                let coverage = f32::from(cover) / 255.0 * opacity;
                self.blend(px as usize, py as usize, color, coverage);
            }
        }
    }
}

/// `color` at `coverage` of its alpha, as premultiplied BGRA bytes.
pub fn premultiplied(color: Argb, coverage: f32) -> [u8; 4] {
    dsa_host_core::color::premultiplied(color, f64::from(coverage)).map(|value| value.round() as u8)
}

/// Reads the user's theme now.
#[cfg(windows)]
pub fn read_theme() -> Theme {
    use super::system_settings::accent_from_dwm;
    const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    const ACCENT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent";
    const DWM: &str = r"Software\Microsoft\Windows\DWM";
    let light = registry::user_dword(PERSONALIZE, "AppsUseLightTheme");
    let transparency = registry::user_dword(PERSONALIZE, "EnableTransparency");
    let palette = registry::user_binary(ACCENT, "AccentPalette");
    let dwm = registry::user_dword(DWM, "AccentColor");
    let accent = match palette.as_deref().and_then(AccentShades::from_palette) {
        Some(shades) => shades,
        None => AccentShades::from_accent(dwm.map(accent_from_dwm).unwrap_or(DEFAULT_ACCENT)),
    };
    Theme {
        dark: light == Some(0),
        transparency: transparency != Some(0),
        high_contrast: high_contrast(),
        accent,
        build: crate::android_vm::windows_build()
            .map(|(build, _)| build)
            .unwrap_or(0),
    }
}

/// Whether the taskbar, its previews and its flyouts use the light theme
/// (`SystemUsesLightTheme`), which is set apart from the apps' theme.
#[cfg(windows)]
pub fn taskbar_is_light() -> bool {
    const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    registry::user_dword(PERSONALIZE, "SystemUsesLightTheme") == Some(1)
}

/// The high contrast theme's colors, while one is on.
#[cfg(windows)]
pub fn high_contrast() -> Option<HighContrast> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetSysColor, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW,
        COLOR_WINDOWTEXT, SYS_COLOR_INDEX,
    };
    use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETHIGHCONTRAST};
    // SAFETY: a structure of the size it says, filled by the call.
    let on = unsafe {
        let mut contrast: HIGHCONTRASTW = std::mem::zeroed();
        contrast.cbSize = std::mem::size_of::<HIGHCONTRASTW>() as u32;
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            &mut contrast as *mut HIGHCONTRASTW as *mut std::ffi::c_void,
            0,
        ) != 0
            && contrast.dwFlags & HCF_HIGHCONTRASTON != 0
    };
    if !on {
        return None;
    }
    let color = |index: SYS_COLOR_INDEX| {
        // SAFETY: a plain read of a system color.
        let bgr = unsafe { GetSysColor(index) };
        0xFF00_0000 | ((bgr & 0xff) << 16) | (bgr & 0xff00) | ((bgr >> 16) & 0xff)
    };
    Some(HighContrast {
        window: color(COLOR_WINDOW),
        text: color(COLOR_WINDOWTEXT),
        highlight: color(COLOR_HIGHLIGHT),
        highlight_text: color(COLOR_HIGHLIGHTTEXT),
        gray_text: color(COLOR_GRAYTEXT),
    })
}

/// The current user's registry values the theme is read from.
#[cfg(windows)]
mod registry {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, REG_ROUTINE_FLAGS, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Reads the value into `out`; how many bytes it has, or None when it is not there.
    fn read(path: &str, name: &str, kind: REG_ROUTINE_FLAGS, out: &mut [u8]) -> Option<usize> {
        let (path, name) = (wide(path), wide(name));
        let mut size = out.len() as u32;
        // SAFETY: NUL-terminated strings and a buffer with its size in bytes, all outliving
        // the call.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                name.as_ptr(),
                kind,
                std::ptr::null_mut(),
                out.as_mut_ptr().cast(),
                &mut size,
            )
        };
        (status == 0).then_some(size as usize)
    }

    pub fn user_dword(path: &str, name: &str) -> Option<u32> {
        let mut value = [0u8; 4];
        read(path, name, RRF_RT_REG_DWORD, &mut value)?;
        Some(u32::from_le_bytes(value))
    }

    pub fn user_binary(path: &str, name: &str) -> Option<Vec<u8>> {
        let mut value = vec![0u8; 64];
        let size = read(path, name, RRF_RT_REG_BINARY, &mut value)?;
        value.truncate(size.min(64));
        Some(value)
    }
}

/// Text and icon glyphs drawn by DirectWrite into coverage masks.
#[cfg(windows)]
#[path = "fluent_text.rs"]
pub mod text;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr12_the_menu_follows_the_light_and_the_dark_theme() {
        let light = Theme::light();
        let dark = Theme {
            dark: true,
            ..light
        };
        let (light, dark) = (menu_palette(&light), menu_palette(&dark));
        // WinUI's TextFillColorPrimary: near-black on light, white on dark.
        assert_eq!(light.text, 0xE400_0000);
        assert_eq!(dark.text, 0xFFFF_FFFF);
        // SubtleFillColorSecondary behind the item the pointer is on.
        assert_eq!(light.hover, 0x0900_0000);
        assert_eq!(dark.hover, 0x0FFF_FFFF);
        // A pressed item keeps TextFillColorPrimary, as WinUI's does.
        assert_eq!(light.text_pressed, light.text);
        assert_eq!(dark.text_pressed, dark.text);
    }

    #[test]
    fn fr24_the_menu_opens_with_winuis_control_timings() {
        let entrance = menu_entrance(144);
        assert_eq!((entrance.slide_ms, entrance.fade_ms), (250, 83));
        assert_eq!(entrance.spline, (0.0, 0.0, 0.0, 1.0));
        // The slide grows with the scale: 16 px at 100% is 24 at 150%.
        assert_eq!(entrance.distance, 24.0);
    }

    #[test]
    fn fr24_the_menu_casts_fluents_flyout_shadow() {
        let light = menu_shadow(&Theme::light()).unwrap();
        // 12% and 14% black on light: a tight one, and one 8 px down blurred by 16.
        assert_eq!((light[0].blur, light[0].color), (2.0, 0x1F00_0000));
        assert_eq!((light[1].offset_y, light[1].blur), (8.0, 16.0));
        assert_eq!(light[1].color, 0x2400_0000);
        // Twice as dark on dark.
        let dark = menu_shadow(&Theme {
            dark: true,
            ..Theme::light()
        })
        .unwrap();
        assert_eq!((dark[0].color, dark[1].color), (0x3D00_0000, 0x4700_0000));
        // None under high contrast.
        let contrast = Theme {
            high_contrast: Some(HighContrast {
                window: 0xFF00_0000,
                text: 0xFFFF_FFFF,
                highlight: 0xFF1A_EBFF,
                highlight_text: 0xFF00_0000,
                gray_text: 0xFF3F_F23F,
            }),
            ..Theme::light()
        };
        assert!(menu_shadow(&contrast).is_none());
    }

    #[test]
    fn fr24_the_menu_is_tinted_as_winuis_acrylic_and_outlined() {
        let light = menu_palette(&Theme::light());
        let dark = menu_palette(&Theme {
            dark: true,
            ..Theme::light()
        });
        // AcrylicBackgroundFillColorDefault over DWM's acrylic: #FCFCFC at a luminosity
        // opacity of 0.85 on light; #2C2C2C at 0.96 under a 0.15 tint on dark.
        assert_eq!(light.background, 0xD9FC_FCFC);
        assert_eq!(dark.background, 0xF62C_2C2C);
        // SurfaceStrokeColorFlyout, one pixel.
        assert_eq!((light.stroke, light.stroke_width), (0x0F00_0000, 1));
        assert_eq!((dark.stroke, dark.stroke_width), (0x3300_0000, 1));
        assert!(light.rounded);
        // The check mark and the chevron in TextFillColorSecondary, the check turning
        // primary under the pointer, the chevron tertiary when pressed.
        assert_eq!(
            (light.check, light.check_highlighted),
            (0x9E00_0000, 0xE400_0000)
        );
        assert_eq!(
            (dark.chevron, dark.chevron_pressed),
            (0xC5FF_FFFF, 0x87FF_FFFF)
        );
        assert_eq!(dark.shortcut, 0xC5FF_FFFF);
        // FocusStrokeColorOuter and Inner.
        assert_eq!(
            (light.focus_outer, light.focus_inner),
            (0xE400_0000, 0xB3FF_FFFF)
        );
        assert_eq!(
            (dark.focus_outer, dark.focus_inner),
            (0xFFFF_FFFF, 0xB300_0000)
        );
    }

    #[test]
    fn fr12_the_menu_is_acrylic_only_where_windows_draws_it_and_the_user_wants_it() {
        let theme = Theme::light();
        assert_eq!(theme.backdrop(), Backdrop::Acrylic);
        // Windows 11 before 22H2 has no system backdrop, and Windows 10 no rounded corners.
        let early = Theme {
            build: 22000,
            ..theme
        };
        assert_eq!(early.backdrop(), Backdrop::Solid);
        assert!(early.rounded());
        let ten = Theme {
            build: 19045,
            ..theme
        };
        assert_eq!(ten.backdrop(), Backdrop::Solid);
        assert!(!ten.rounded());
        // Transparency effects off: solid, and opaque.
        let off = Theme {
            transparency: false,
            ..theme
        };
        assert_eq!(off.backdrop(), Backdrop::Solid);
        assert_eq!(menu_palette(&off).background, 0xFFF9_F9F9);
        assert_eq!(
            menu_palette(&Theme { dark: true, ..off }).background,
            0xFF2C_2C2C
        );
    }

    #[test]
    fn fr12_a_high_contrast_theme_draws_the_menu_in_its_own_colors() {
        let hc = HighContrast {
            window: 0xFF00_0000,
            text: 0xFFFF_FFFF,
            highlight: 0xFF1A_EBFF,
            highlight_text: 0xFF00_0000,
            gray_text: 0xFF3F_F23F,
        };
        let theme = Theme {
            high_contrast: Some(hc),
            ..Theme::light()
        };
        assert_eq!(theme.backdrop(), Backdrop::Solid);
        let palette = menu_palette(&theme);
        assert_eq!(palette.background, 0xFF00_0000);
        assert_eq!(palette.hover, hc.highlight);
        assert_eq!(palette.text_highlighted, hc.highlight_text);
        assert_eq!(palette.text_disabled, hc.gray_text);
        // The border in the text color, two pixels thick.
        assert_eq!((palette.stroke, palette.stroke_width), (hc.text, 2));
    }

    #[test]
    fn fr12_the_accent_shades_are_read_from_explorers_palette() {
        // Light3, Light2, Light1, Accent, Dark1, Dark2, Dark3, unused: R, G, B, A each.
        let palette: Vec<u8> = [
            [0x99, 0xEB, 0xFF, 0],
            [0x4C, 0xC2, 0xFF, 0],
            [0x00, 0x91, 0xF8, 0],
            [0x00, 0x78, 0xD4, 0],
            [0x00, 0x67, 0xC0, 0],
            [0x00, 0x3E, 0x92, 0],
            [0x00, 0x1A, 0x68, 0],
            [0xF7, 0x63, 0x0C, 0],
        ]
        .concat();
        let shades = AccentShades::from_palette(&palette).unwrap();
        assert_eq!(shades.light2, 0xFF4C_C2FF);
        assert_eq!(shades.base, 0xFF00_78D4);
        assert_eq!(shades.dark1, 0xFF00_67C0);
        assert_eq!(AccentShades::from_palette(&palette[..20]), None);
        let made = AccentShades::from_accent(0xFF00_78D4);
        assert!((made.light2 & 0xff) > 0xd4 && (made.dark1 & 0xff) < 0xd4);
    }

    #[test]
    fn fr12_shapes_are_smoothed_along_their_edges_and_premultiplied() {
        let mut pixels = vec![0u8; 20 * 20 * 4];
        let mut canvas = Canvas {
            width: 20,
            height: 20,
            pixels: &mut pixels,
        };
        canvas.fill_rounded(0.0, 0.0, 20.0, 20.0, 10.0, 0x80FF_FFFF);
        let alpha = |x: usize, y: usize| pixels[(y * 20 + x) * 4 + 3];
        assert_eq!(alpha(10, 10), 0x80);
        assert_eq!(alpha(0, 0), 0, "a circle leaves its corners clear");
        let edge = alpha(0, 10);
        assert!(
            edge > 0 && edge <= 0x80,
            "the edge is partly covered: {edge}"
        );
        assert!(pixels
            .chunks_exact(4)
            .all(|p| p[..3].iter().all(|&c| c <= p[3])));
        assert_eq!(premultiplied(0xFF10_2030, 1.0), [0x30, 0x20, 0x10, 0xFF]);
        assert_eq!(premultiplied(0x0000_0000, 1.0), [0, 0, 0, 0]);
    }
}
