//! The soft shadow under a menu's window, as a WinUI flyout casts at its elevation.
//!
//! DWM gives the menu's window only the small shadow of a popup, and its backdrop covers
//! the whole window, so the shadow cannot be drawn inside it. It is a window of its own,
//! right below the menu's in the z-order: a layered window of the shadow's premultiplied
//! pixels ([`dsa_host_core::flyout::shadows`]) with the menu's own area left clear, so the
//! acrylic does not blur its own shadow. It is transparent to the mouse, so every press goes
//! to whatever is under it and the menu still hit-tests only its own rectangle.

use std::ptr::{null, null_mut};

use dsa_host_core::flyout::{shadows, Margins, Shadow};
use dsa_host_core::widget_windows::paint::Image;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SetWindowPos, ShowWindow,
    UpdateLayeredWindow, HTTRANSPARENT, SWP_NOACTIVATE, SWP_NOSIZE, SW_SHOWNOACTIVATE, ULW_ALPHA,
    WM_NCHITTEST, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::compositor::widgets::px_of_dip;

/// The shadow window of one menu level.
pub(super) struct ShadowWindow {
    hwnd: HWND,
    margins: Margins,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn shadow_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Every press goes to what is under the shadow.
        WM_NCHITTEST => HTTRANSPARENT as LRESULT,
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Registers the shadow's window class once, and returns its name.
fn register_class() -> Vec<u16> {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    let class = wide(&format!("DsaFluentMenuShadow_{}", std::process::id()));
    REGISTERED.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(shadow_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            // SAFETY: the module handle of this process.
            hInstance: unsafe { GetModuleHandleW(null()) },
            hIcon: null_mut(),
            hCursor: null_mut(),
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

impl ShadowWindow {
    /// The shadow of `layers` (in device-independent pixels) for a menu of `size` pixels
    /// with corners rounded to `radius` pixels at `dpi`, its menu's top left corner at `at`
    /// on the screen, shown right below the menu's window `menu` at `alpha` (0 to 255) of its
    /// opacity. None when it cannot be
    /// made, and the menu then has DWM's shadow alone.
    pub(super) fn open(
        layers: &[Shadow],
        size: (i32, i32),
        radius: f32,
        dpi: u32,
        at: (i32, i32),
        menu: HWND,
        alpha: u8,
    ) -> Option<ShadowWindow> {
        let scale = px_of_dip(1000, dpi) as f32 / 1000.0;
        let scaled: Vec<Shadow> = layers.iter().map(|layer| layer.scaled(scale)).collect();
        let (w, h) = (size.0.max(1) as u32, size.1.max(1) as u32);
        let (picture, margins) = shadows(&scaled, w, h, radius);
        let class = register_class();
        // SAFETY: a popup of this thread of a class registered above, updated from a DIB
        // made, used and freed here.
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST,
                class.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            );
            if hwnd.is_null() {
                return None;
            }
            let window = ShadowWindow { hwnd, margins };
            let origin = window.origin(at);
            if !update(hwnd, &picture, origin, alpha) {
                return None;
            }
            window.move_to(at, menu);
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Some(window)
        }
    }

    /// Where the shadow's window goes for a menu whose top left corner is at `at`.
    fn origin(&self, at: (i32, i32)) -> (i32, i32) {
        (at.0 - self.margins.left, at.1 - self.margins.top)
    }

    /// Moves the shadow under a menu whose top left corner is now at `at`, right below the
    /// menu's window `menu`.
    pub(super) fn move_to(&self, at: (i32, i32), menu: HWND) {
        let (x, y) = self.origin(at);
        // SAFETY: windows of this thread.
        unsafe {
            SetWindowPos(self.hwnd, menu, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    /// Sets how opaque the whole shadow is, 0 to 255, as the menu fades in.
    pub(super) fn set_opacity(&self, alpha: u8) {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // SAFETY: a layered window of this thread; only its blend changes.
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                null_mut(),
                null(),
                null(),
                null_mut(),
                null(),
                0,
                &blend,
                ULW_ALPHA,
            );
        }
    }
}

impl Drop for ShadowWindow {
    fn drop(&mut self) {
        // SAFETY: the shadow's own window, on this thread.
        unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Gives the layered window `hwnd` the premultiplied BGRA pixels of `picture` at `alpha` of
/// their opacity, its top left corner at `at` on the screen. False when it could not.
unsafe fn update(hwnd: HWND, picture: &Image, at: (i32, i32), alpha: u8) -> bool {
    let (pixels, width, height) = (&picture.pixels, picture.width, picture.height);
    let screen = GetDC(null_mut());
    let memory = CreateCompatibleDC(screen);
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        biHeight: -(height as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..std::mem::zeroed()
    };
    let mut bits: *mut std::ffi::c_void = null_mut();
    let bitmap = CreateDIBSection(memory, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    let size = (width * height * 4) as usize;
    let mut done = false;
    if !memory.is_null() && !bitmap.is_null() && !bits.is_null() && pixels.len() >= size {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, size);
        let old = SelectObject(memory, bitmap);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let position = POINT { x: at.0, y: at.1 };
        let extent = SIZE {
            cx: width as i32,
            cy: height as i32,
        };
        let source = POINT { x: 0, y: 0 };
        done = UpdateLayeredWindow(
            hwnd, screen, &position, &extent, memory, &source, 0, &blend, ULW_ALPHA,
        ) != 0;
        SelectObject(memory, old);
    }
    if !bitmap.is_null() {
        DeleteObject(bitmap);
    }
    if !memory.is_null() {
        DeleteDC(memory);
    }
    ReleaseDC(null_mut(), screen);
    done
}
