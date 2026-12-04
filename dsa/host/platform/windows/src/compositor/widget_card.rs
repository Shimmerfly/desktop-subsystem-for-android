//! The card of a widget being edited, on Windows: what a long press on a widget opens under
//! it, as a phone's home screen does.
//!
//! The card is the one every host shares (`dsa_host_core::widget_windows::card`): rounded
//! frosted glass right below the widget (above it near the bottom of the screen), a pointer
//! aimed at the widget, the app's name with an info button, and a darker band with Widget
//! settings, Resize and Remove from home. What is here is Windows' own: a layered window that
//! shows it, the glass made from a picture of the screen under the card taken as it opens and
//! blurred, Segoe UI Variable text and Segoe Fluent Icons glyphs, the user's theme, and the
//! card's UI Automation tree, a Menu of MenuItems as the widget's menu has, so Narrator reads
//! it.
//!
//! [`show`] opens the card and runs the thread's messages until it closes, as the widget's
//! menu does, and returns the command of the widget's menu that the part chosen stands for
//! ([`CardLayout::command_of`]), with the part's place on the screen. It takes the
//! foreground, so the keyboard reaches it, and the mouse, so a press anywhere else closes it.
//! Esc closes it; the arrow keys and Tab move between its parts; Enter and Space choose.

pub use dsa_host_core::widget_windows::card::*;

use super::fluent::{Argb, Theme};
use super::widgets::ScreenRect;

/// The card's colors in `theme`: frosted glass while transparency effects are on, solid when
/// they are off, and the high contrast theme's colors while one is on. The accent rings the
/// part the keyboard is on.
pub fn card_look(theme: &Theme) -> CardLook {
    if let Some(contrast) = theme.high_contrast {
        return CardLook::contrast(contrast.window, contrast.text, contrast.highlight);
    }
    let accent: Argb = if theme.dark {
        theme.accent.light2
    } else {
        theme.accent.dark1
    };
    CardLook::new(theme.dark, accent, theme.transparency)
}

/// The Segoe Fluent Icons glyph of an action: a gear, the arrows of Resize, a trash can, a plus
/// in a square for Create widget stack and a pencil for Edit stack.
pub fn action_glyph(action: CardAction) -> char {
    use super::fluent::glyph;
    match action {
        CardAction::Settings => glyph::SETTINGS,
        CardAction::Resize => glyph::RESIZE,
        CardAction::Remove => glyph::DELETE,
        CardAction::CreateStack => glyph::ADD_TO,
        CardAction::EditStack => glyph::EDIT,
    }
}

/// A screen rectangle (left, top, right and bottom) of a part at `bounds` in the card's
/// window, which is at `window` on the screen.
pub fn on_screen(window: ScreenRect, bounds: Rect) -> ScreenRect {
    let (x, y, w, h) = bounds;
    (
        window.0 + x,
        window.1 + y,
        window.0 + x + w,
        window.1 + y + h,
    )
}

#[cfg(windows)]
pub use window::{closed_by_key, label_widths, picture, show, Request};

#[cfg(windows)]
mod window {
    use std::cell::{Cell, RefCell};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
        SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        BLENDFUNCTION, DIB_RGB_COLORS, SRCCOPY,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetCapture, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_DOWN, VK_ESCAPE, VK_LEFT,
        VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
        GetMessageW, GetWindowRect, IsWindow, KillTimer, LoadCursorW, PostQuitMessage,
        RegisterClassExW, SetCursor, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
        TranslateMessage, UpdateLayeredWindow, HTCLIENT, HWND_TOPMOST, IDC_ARROW, MSG,
        SWP_NOACTIVATE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_ACTIVATE, WM_ACTIVATEAPP, WM_CANCELMODE,
        WM_CAPTURECHANGED, WM_CHAR, WM_DESTROY, WM_GETOBJECT, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCHITTEST, WM_RBUTTONDOWN, WM_SETCURSOR, WM_SYSCHAR,
        WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_POPUP,
    };

    use dsa_host_core::widget_windows::menu::{menu_text, MenuText};
    use dsa_host_core::widget_windows::paint::Image;
    use dsa_host_core::widgets::WidgetProvider;

    use super::{
        action_glyph, card_actions_with_stack, card_appear, card_layout, card_look, card_title,
        draw_card, on_screen, CardAction, CardLayout, CardLook, CardPart, CardState, Rect,
        ScreenRect, ICON_DIP, LABEL_TEXT_DIP, TITLE_TEXT_DIP,
    };
    use crate::compositor::fluent::glyph;
    use crate::compositor::fluent::text::{self, Align, ICON_FACES, TEXT_FACES};
    use crate::compositor::fluent::Argb;
    use crate::compositor::fluent::{read_theme, Canvas};
    use crate::compositor::fluent_menu::automation::{self, Action, View, ViewLevel, ViewRow};
    use crate::compositor::fluent_menu::{work_area, WM_MENU_ACTION};

    /// The timer that fades the card in.
    const FADE_TIMER: usize = 1;

    /// A card to show.
    pub struct Request<'a> {
        /// The widget's window, as a number; the card closes if it goes.
        pub owner: isize,
        /// The widget lifted, inside its frame, on the screen: left, top, right and bottom.
        pub target: ScreenRect,
        pub provider: &'a WidgetProvider,
        /// Whether the keyboard opened it: it then starts on its first action.
        pub keyboard: bool,
        /// Whether the widget is in a widget stack, which adds Edit stack.
        pub stacked: bool,
    }

    /// A coverage mask and where it goes in the card's window.
    struct Mask {
        at: Rect,
        cover: Vec<u8>,
    }

    /// The card while it is open.
    struct Session {
        hwnd: HWND,
        owner: HWND,
        layout: CardLayout,
        look: CardLook,
        /// The picture of the screen under the card, taken as it opened.
        behind: Option<Image>,
        title: String,
        /// The names of the parts, in the order of [`CardLayout::parts`].
        names: Vec<String>,
        masks: Vec<Mask>,
        state: CardState,
        opened: Instant,
        view: Arc<Mutex<View>>,
        provider: Option<windows::Win32::UI::Accessibility::IRawElementProviderSimple>,
        announced: Option<CardPart>,
        done: bool,
        result: Option<u32>,
    }

    thread_local! {
        static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
        /// Whether the last card on this thread was closed with Esc.
        static CLOSED_BY_KEY: Cell<bool> = const { Cell::new(false) };
    }

    /// Whether the last card shown on this thread was closed with Esc rather than by a
    /// press, so the widget can end its edit with it.
    pub fn closed_by_key() -> bool {
        CLOSED_BY_KEY.with(Cell::get)
    }

    /// How wide each action's label is in pixels on a monitor of `dpi`, in the text face and
    /// size the card writes it in, which the card's width follows.
    pub fn label_widths(actions: &[CardAction], text: &MenuText, dpi: u32) -> Vec<i32> {
        let font = text::Font::new(&TEXT_FACES, LABEL_TEXT_DIP, dpi);
        actions
            .iter()
            .map(|action| text::measure(action.label(text), &font))
            .collect()
    }

    fn with_session<R>(f: impl FnOnce(&mut Session) -> R) -> Option<R> {
        SESSION.with(|session| match session.try_borrow_mut() {
            Ok(mut session) => session.as_mut().map(f),
            Err(_) => None,
        })
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn lo(l: LPARAM) -> i32 {
        (l & 0xffff) as u16 as i16 as i32
    }

    fn hi(l: LPARAM) -> i32 {
        ((l >> 16) & 0xffff) as u16 as i16 as i32
    }

    /// Shows the card and returns the command of the widget's menu its chosen part stands
    /// for, with the part's place on the screen; None when it closed with none. Called on the
    /// owner's thread, which it runs the messages of while the card is open; no state of the
    /// caller may be borrowed meanwhile.
    pub fn show(request: Request<'_>) -> Option<(u32, ScreenRect)> {
        let busy = SESSION.with(|session| match session.try_borrow() {
            Ok(session) => session.is_some(),
            Err(_) => true,
        });
        if busy {
            return None;
        }
        CLOSED_BY_KEY.with(|c| c.set(false));
        let class = register_class();
        let theme = read_theme();
        let text = menu_text(crate::ui_language::user_language());
        let title = card_title(&text, request.provider);
        let actions = card_actions_with_stack(request.provider, request.stacked);
        let target = request.target;
        // SAFETY: a hidden layered popup of this thread, made at the widget's corner so it
        // takes the DPI of the widget's monitor.
        let hwnd = unsafe {
            let name = wide(&title);
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class.as_ptr(),
                name.as_ptr(),
                WS_POPUP,
                target.0,
                target.3,
                1,
                1,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        // SAFETY: a window of this thread.
        let dpi = match unsafe { GetDpiForWindow(hwnd) } {
            0 => 96,
            dpi => dpi,
        };
        let area = work_area(hwnd).unwrap_or((
            target.0 - 4000,
            target.1 - 4000,
            target.2 + 4000,
            target.3 + 4000,
        ));
        let widths = label_widths(&actions, &text, dpi);
        let layout = card_layout(target, area, dpi, &actions, &widths);
        let look = card_look(&theme);
        // The glass shows what is under the card now, taken before the card covers it.
        let behind = look.glass().then(|| capture(layout.window)).flatten();
        let masks = masks(&layout, &text, &title, look.text);
        let mut names: Vec<String> = actions
            .iter()
            .map(|action| action.label(&text).to_string())
            .collect();
        names.push(text.app_info.to_string());
        // SAFETY: a plain query.
        let previous = unsafe { GetForegroundWindow() };
        let focus = request.keyboard.then(|| layout.next(None, true));
        SESSION.with(|session| {
            *session.borrow_mut() = Some(Session {
                hwnd,
                owner: request.owner as HWND,
                layout,
                look,
                behind,
                title,
                names,
                masks,
                state: CardState {
                    focus,
                    ..CardState::default()
                },
                opened: Instant::now(),
                view: Arc::new(Mutex::new(View::open())),
                provider: None,
                announced: None,
                done: false,
                result: None,
            })
        });
        present();
        sync_view();
        let window = with_session(|s| s.layout.window).unwrap_or(target);
        // SAFETY: the card's own window, on this thread. It takes the foreground so the
        // keyboard reaches it (this thread just had the user's press), and the mouse so a
        // press anywhere else closes it.
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                window.0,
                window.1,
                window.2 - window.0,
                window.3 - window.1,
                SWP_NOACTIVATE,
            );
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
            SetCapture(hwnd);
            SetTimer(hwnd, FADE_TIMER, 15, None);
        }
        let view = view();
        automation::raise_opened(&view, 0);
        announce();
        run(hwnd);
        let chosen = close(previous);
        // Nothing of DirectWrite stays held while no card is open.
        text::release();
        chosen
    }

    /// The card's UI Automation view.
    fn view() -> Arc<Mutex<View>> {
        with_session(|s| Arc::clone(&s.view)).unwrap_or_default()
    }

    /// The pixels of the screen at `rect` (left, top, right and bottom), as premultiplied BGRA
    /// rows, opaque. None when they cannot be read.
    fn capture(rect: ScreenRect) -> Option<Image> {
        let (width, height) = ((rect.2 - rect.0).max(1), (rect.3 - rect.1).max(1));
        // SAFETY: a DIB section of the rectangle's size, selected into a memory DC that the
        // screen is copied into, read while it is alive, and freed after.
        unsafe {
            let screen = GetDC(null_mut());
            if screen.is_null() {
                return None;
            }
            let memory = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits: *mut core::ffi::c_void = null_mut();
            let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let mut out = None;
            if !memory.is_null() && !bitmap.is_null() && !bits.is_null() {
                let old = SelectObject(memory, bitmap);
                let copied =
                    BitBlt(memory, 0, 0, width, height, screen, rect.0, rect.1, SRCCOPY) != 0;
                if copied {
                    let size = (width * height * 4) as usize;
                    let mut pixels = std::slice::from_raw_parts(bits as *const u8, size).to_vec();
                    // The screen has no alpha of its own: every pixel of it is opaque.
                    for pixel in pixels.chunks_exact_mut(4) {
                        pixel[3] = 255;
                    }
                    out = Some(Image {
                        width: width as u32,
                        height: height as u32,
                        pixels,
                    });
                }
                SelectObject(memory, old);
            }
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            if !memory.is_null() {
                DeleteDC(memory);
            }
            ReleaseDC(null_mut(), screen);
            out
        }
    }

    /// The text and glyphs of the card, rasterized at its DPI: the app's name, the info
    /// button's "i", and each action's icon and label.
    fn masks(layout: &CardLayout, text: &MenuText, title: &str, ink: Argb) -> Vec<Mask> {
        let draw = |content: &str, faces: &[&str], size_dip: u32, at: Rect| {
            let size = (at.2.max(0) as usize, at.3.max(0) as usize);
            let font = text::Font::new(faces, size_dip, layout.dpi).ink(ink);
            text::mask(content, &font, size, Align::Center).map(|cover| Mask { at, cover })
        };
        let mut out = Vec::new();
        out.extend(draw(title, &TEXT_FACES, TITLE_TEXT_DIP, layout.title));
        let info = layout.bounds_of(CardPart::Info);
        out.extend(draw(&glyph::INFO.to_string(), &ICON_FACES, ICON_DIP, info));
        for cell in &layout.cells {
            let icon = action_glyph(cell.action).to_string();
            out.extend(draw(&icon, &ICON_FACES, ICON_DIP, cell.icon));
            let label = cell.action.label(text);
            out.extend(draw(label, &TEXT_FACES, LABEL_TEXT_DIP, cell.label));
        }
        out
    }

    /// Runs this thread's messages until the card is done.
    fn run(hwnd: HWND) {
        loop {
            let (done, owner) = with_session(|s| (s.done, s.owner)).unwrap_or((true, null_mut()));
            // SAFETY: plain queries of windows that may have gone.
            let gone = unsafe { (!owner.is_null() && IsWindow(owner) == 0) || IsWindow(hwnd) == 0 };
            if done || gone {
                return;
            }
            // SAFETY: the usual message loop; WM_QUIT is put back for the caller's loop.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                match GetMessageW(&mut msg, null_mut(), 0, 0) {
                    0 => {
                        PostQuitMessage(msg.wParam as i32);
                        return;
                    }
                    -1 => return,
                    _ => {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
    }

    /// Closes the card, gives the foreground back to the window that had it when the card
    /// still has it, and returns what was chosen with its place on the screen.
    fn close(previous: HWND) -> Option<(u32, ScreenRect)> {
        let (hwnd, result, bounds, view, provider) = with_session(|s| {
            s.done = true;
            let bounds = s
                .state
                .focus
                .map(|part| on_screen(s.layout.window, s.layout.bounds_of(part)))
                .unwrap_or(s.layout.window);
            (
                s.hwnd,
                s.result,
                bounds,
                Arc::clone(&s.view),
                s.provider.take(),
            )
        })?;
        automation::raise_closed(&view, 0);
        automation::release(hwnd as isize, provider);
        // SAFETY: the card's window, on this thread, and plain queries of others.
        unsafe {
            KillTimer(hwnd, FADE_TIMER);
            if GetCapture() == hwnd {
                ReleaseCapture();
            }
            if GetForegroundWindow() == hwnd && !previous.is_null() && IsWindow(previous) != 0 {
                SetForegroundWindow(previous);
            }
            DestroyWindow(hwnd);
        }
        if let Ok(mut view) = view.lock() {
            view.alive = false;
            view.levels.clear();
        }
        SESSION.with(|session| *session.borrow_mut() = None);
        result.map(|command| (command, bounds))
    }

    /// Registers the card's window class once, and returns its name.
    fn register_class() -> Vec<u16> {
        static REGISTERED: std::sync::Once = std::sync::Once::new();
        let class = wide(&format!("DsaWidgetCard_{}", std::process::id()));
        REGISTERED.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(card_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                // SAFETY: the module handle of this process.
                hInstance: unsafe { GetModuleHandleW(null()) },
                hIcon: null_mut(),
                // SAFETY: a system cursor.
                hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: class.as_ptr(),
                hIconSm: null_mut(),
            };
            // SAFETY: the system copies the name; the class lives as long as the process.
            unsafe { RegisterClassExW(&wc) };
        });
        class
    }

    /// The card's picture laid out as `layout`, in `look`, over `behind` (the screen under
    /// it), with `state`'s highlights and its text: the app's name `title`, the info button's
    /// "i", and each action's icon and label in `text`'s words.
    pub fn picture(
        layout: &CardLayout,
        look: &CardLook,
        behind: Option<&Image>,
        state: CardState,
        text: &MenuText,
        title: &str,
    ) -> Vec<u8> {
        compose(
            layout,
            look,
            behind,
            state,
            &masks(layout, text, title, look.text),
        )
    }

    /// The card's picture with `masks` written over it in its text color.
    fn compose(
        layout: &CardLayout,
        look: &CardLook,
        behind: Option<&Image>,
        state: CardState,
        masks: &[Mask],
    ) -> Vec<u8> {
        let mut pixels = draw_card(layout, behind, look, state);
        let (width, height) = layout.size();
        let mut canvas = Canvas {
            width: width as usize,
            height: height as usize,
            pixels: &mut pixels,
        };
        for mask in masks {
            let (x, y, w, h) = mask.at;
            canvas.draw_mask(
                x,
                y,
                w.max(0) as usize,
                h.max(0) as usize,
                &mask.cover,
                look.text,
                1.0,
            );
        }
        pixels
    }

    /// Draws the card as it looks now and hands it to its layered window, at the opacity it
    /// has faded in to.
    fn present() {
        let drawn = with_session(|s| {
            let pixels = compose(&s.layout, &s.look, s.behind.as_ref(), s.state, &s.masks);
            let opacity = (card_appear(s.opened.elapsed()) * 255.0).round() as u8;
            (s.hwnd, s.layout.window, pixels, opacity)
        });
        let Some((hwnd, window, pixels, opacity)) = drawn else {
            return;
        };
        let (width, height) = (window.2 - window.0, window.3 - window.1);
        // SAFETY: a DIB section of the window's size, filled from `pixels`, selected into a
        // memory DC for UpdateLayeredWindow and freed after.
        unsafe {
            let screen = GetDC(null_mut());
            let memory = CreateCompatibleDC(screen);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut bits: *mut core::ffi::c_void = null_mut();
            let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let size = (width.max(0) * height.max(0) * 4) as usize;
            if !bitmap.is_null() && !bits.is_null() && pixels.len() >= size {
                std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, size);
                let old = SelectObject(memory, bitmap);
                let at = POINT {
                    x: window.0,
                    y: window.1,
                };
                let extent = SIZE {
                    cx: width,
                    cy: height,
                };
                let source = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: opacity,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                UpdateLayeredWindow(
                    hwnd, screen, &at, &extent, memory, &source, 0, &blend, ULW_ALPHA,
                );
                SelectObject(memory, old);
            }
            if !bitmap.is_null() {
                DeleteObject(bitmap);
            }
            DeleteDC(memory);
            ReleaseDC(null_mut(), screen);
        }
    }

    /// Writes what UI Automation reads of the card now: a Menu named after the app, whose
    /// MenuItems are the actions and the info button.
    fn sync_view() {
        with_session(|s| {
            let parts = s.layout.parts();
            let rows = parts
                .iter()
                .enumerate()
                .map(|(entry, part)| {
                    let (l, t, r, b) = on_screen(s.layout.window, s.layout.bounds_of(*part));
                    ViewRow {
                        entry,
                        name: s.names.get(entry).cloned().unwrap_or_default(),
                        separator: false,
                        enabled: true,
                        checked: None,
                        submenu: false,
                        expanded: false,
                        access_key: None,
                        shortcut: None,
                        bounds: (l, t, r - l, b - t),
                    }
                })
                .collect();
            let focus = s
                .state
                .focus
                .and_then(|part| parts.iter().position(|p| *p == part));
            if let Ok(mut view) = s.view.lock() {
                view.alive = true;
                view.root = s.hwnd as isize;
                view.levels = vec![ViewLevel {
                    hwnd: s.hwnd as isize,
                    name: s.title.clone(),
                    rows,
                    focus,
                }];
            }
        });
    }

    /// Tells UI Automation of the part the keyboard is on now, when it changed.
    fn announce() {
        let changed = with_session(|s| {
            let now = s.state.focus;
            let was = std::mem::replace(&mut s.announced, now);
            let entry = now.and_then(|part| s.layout.parts().iter().position(|p| *p == part));
            (now != was).then_some(entry).flatten()
        })
        .flatten();
        if let Some(entry) = changed {
            automation::raise_focus(&view(), 0, entry);
        }
    }

    /// Ends the card with `part` chosen, or with nothing.
    fn finish(part: Option<CardPart>) {
        with_session(|s| {
            if !s.done {
                s.done = true;
                if let Some(part) = part {
                    s.state.focus = Some(part);
                }
                s.result = part.and_then(|part| s.layout.command_of(part));
            }
        });
    }

    /// The part at the screen point of a mouse message to the card's window, and whether the
    /// point is on the card at all.
    fn at_point(hwnd: HWND, lparam: LPARAM) -> (Option<CardPart>, bool) {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: a window of this thread and a rectangle to fill.
        unsafe { GetWindowRect(hwnd, &mut rect) };
        // With the mouse captured, a point outside the window comes relative to it as well.
        let (x, y) = (lo(lparam), hi(lparam));
        let inside = x >= 0 && y >= 0 && x < rect.right - rect.left && y < rect.bottom - rect.top;
        with_session(|s| {
            let part = s.layout.hit(x, y);
            (part, inside && (part.is_some() || s.layout.contains(x, y)))
        })
        .unwrap_or((None, false))
    }

    /// Draws the card again and tells UI Automation, after its state changed.
    fn changed() {
        present();
        sync_view();
        announce();
    }

    fn keyed(vk: u16) {
        // SAFETY: a plain read of the keyboard's state.
        let shift = unsafe { GetKeyState(i32::from(VK_SHIFT)) } < 0;
        let step = match vk {
            VK_ESCAPE => {
                CLOSED_BY_KEY.with(|c| c.set(true));
                finish(None);
                return;
            }
            VK_RETURN | VK_SPACE => {
                let focus = with_session(|s| s.state.focus).flatten();
                if focus.is_some() {
                    finish(focus);
                }
                return;
            }
            VK_TAB => !shift,
            VK_RIGHT | VK_DOWN => true,
            VK_LEFT | VK_UP => false,
            _ => return,
        };
        with_session(|s| {
            s.state.focus = Some(s.layout.next(s.state.focus, step));
        });
        changed();
    }

    /// Acts on what UI Automation asked of the part in place `entry`.
    fn act(action: Action, entry: usize) {
        let part = with_session(|s| s.layout.parts().get(entry).copied()).flatten();
        let Some(part) = part else {
            return;
        };
        match action {
            Action::Invoke => finish(Some(part)),
            Action::Focus => {
                with_session(|s| s.state.focus = Some(part));
                changed();
            }
            Action::Expand | Action::Collapse => {}
        }
    }

    unsafe extern "system" fn card_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_NCHITTEST => HTCLIENT as LRESULT,
            WM_SETCURSOR => {
                SetCursor(LoadCursorW(null_mut(), IDC_ARROW));
                1
            }
            WM_TIMER if wparam == FADE_TIMER => {
                let faded = with_session(|s| card_appear(s.opened.elapsed()) >= 1.0);
                present();
                if faded.unwrap_or(true) {
                    KillTimer(hwnd, FADE_TIMER);
                }
                0
            }
            WM_MOUSEMOVE => {
                let (part, _) = at_point(hwnd, lparam);
                let moved = with_session(|s| {
                    let was = std::mem::replace(&mut s.state.hover, part);
                    was != part
                });
                if moved == Some(true) {
                    present();
                }
                0
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let (part, on_card) = at_point(hwnd, lparam);
                if !on_card {
                    // A press beside the card closes it; the widget's window decides what
                    // else the press does.
                    finish(None);
                } else if msg == WM_LBUTTONDOWN {
                    with_session(|s| s.state.pressed = part);
                    present();
                }
                0
            }
            WM_LBUTTONUP => {
                let (part, _) = at_point(hwnd, lparam);
                let pressed = with_session(|s| s.state.pressed.take()).flatten();
                if pressed.is_some() && pressed == part {
                    finish(part);
                } else {
                    present();
                }
                0
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                keyed(wparam as u16);
                0
            }
            // The characters the keys make are not wanted: no beep, no system menu.
            WM_CHAR | WM_SYSCHAR => 0,
            WM_ACTIVATE => {
                // Another window took the foreground.
                if wparam & 0xffff == 0 {
                    finish(None);
                }
                0
            }
            WM_ACTIVATEAPP => {
                if wparam == 0 {
                    finish(None);
                }
                0
            }
            WM_CAPTURECHANGED => {
                if lparam as HWND != hwnd {
                    finish(None);
                }
                0
            }
            WM_CANCELMODE => {
                finish(None);
                0
            }
            WM_MENU_ACTION => {
                if let Some(action) = Action::from_code(wparam) {
                    act(action, (lparam as usize) & 0xffff);
                }
                0
            }
            WM_GETOBJECT => {
                let answered = with_session(|s| {
                    let view = Arc::clone(&s.view);
                    s.provider
                        .get_or_insert_with(|| automation::level_provider(&view, 0))
                        .clone()
                });
                match answered.and_then(|p| automation::answer(hwnd as isize, wparam, lparam, &p)) {
                    Some(result) => result,
                    None => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_DESTROY => 0,
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::fluent::{HighContrast, Theme};

    /// The card is frosted glass on the user's theme while transparency effects are on,
    /// solid when they are off, and in the high contrast theme's colors while one is on; the
    /// keyboard's ring is the accent.
    #[test]
    fn fr12_the_widget_card_follows_the_users_theme() {
        let light = card_look(&Theme::light());
        assert!(light.glass());
        assert_eq!(light.focus, Theme::light().accent.dark1 | 0xFF00_0000);
        let dark = card_look(&Theme {
            dark: true,
            ..Theme::light()
        });
        assert!(dark.glass());
        assert_ne!(light.text, dark.text);
        let opaque = card_look(&Theme {
            transparency: false,
            ..Theme::light()
        });
        assert!(!opaque.glass());
        let contrast = HighContrast {
            window: 0xFF00_0000,
            text: 0xFFFF_FFFF,
            highlight: 0xFF1A_EBFF,
            highlight_text: 0xFF00_0000,
            gray_text: 0xFF3F_F23F,
        };
        let high = card_look(&Theme {
            high_contrast: Some(contrast),
            ..Theme::light()
        });
        assert!(!high.glass());
        assert_eq!(high.text, 0xFFFF_FFFF);
        assert_eq!(high.focus, 0xFF1A_EBFF);
    }

    /// Each action has an outline icon of its own: a gear, the arrows of Resize, a trash can.
    #[test]
    fn fr12_each_card_action_has_its_own_icon() {
        use crate::compositor::fluent::glyph;
        assert_eq!(action_glyph(CardAction::Settings), glyph::SETTINGS);
        assert_eq!(action_glyph(CardAction::Resize), glyph::RESIZE);
        assert_eq!(action_glyph(CardAction::Remove), glyph::DELETE);
        assert_eq!(action_glyph(CardAction::CreateStack), glyph::ADD_TO);
        assert_eq!(action_glyph(CardAction::EditStack), glyph::EDIT);
        assert_eq!(
            on_screen((100, 200, 500, 400), (10, 20, 30, 40)),
            (110, 220, 140, 260)
        );
    }
}
