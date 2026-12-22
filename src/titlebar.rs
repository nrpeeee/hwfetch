//! Recolors the native Windows title bar to match the app: black caption, white title text and a
//! purple window border. It stays Windows' own title bar, so snap layouts, Aero Snap, resizing,
//! double-click-to-maximize and the caption buttons all keep working exactly as before.
//!
//! The colors use DWM attributes from Windows 11 (build 22000+). Windows 10 ignores those and
//! shows the standard dark title bar from the immersive-dark-mode attribute instead.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};

/// Matches `T.bg` in ui/theme.slint.
const CAPTION_RGB: (u8, u8, u8) = (0x00, 0x00, 0x00);
/// Matches `T.text`.
const TEXT_RGB: (u8, u8, u8) = (0xFF, 0xFF, 0xFF);
/// Matches `T.purple`, the accent used for bars and gauges.
const BORDER_RGB: (u8, u8, u8) = (0x8A, 0x2B, 0xE2);

/// Win32 COLORREF is 0x00BBGGRR.
const fn colorref((r, g, b): (u8, u8, u8)) -> COLORREF {
    COLORREF((b as u32) << 16 | (g as u32) << 8 | r as u32)
}

/// The native window, once it exists.
fn hwnd(window: &slint::Window) -> Option<HWND> {
    let handle = window.window_handle();
    let RawWindowHandle::Win32(win32) = handle.window_handle().ok()?.as_raw() else {
        return None;
    };
    Some(HWND(win32.hwnd.get() as *mut core::ffi::c_void))
}

/// Whether the window is minimized right now, asked from Windows directly.
pub(crate) fn is_minimized(window: &slint::Window) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    hwnd(window).is_some_and(|hwnd| unsafe { IsIconic(hwnd) }.as_bool())
}

/// Applies the colors to `window`. Returns `false` while the native window does not exist yet
/// (the winit backend creates it once the event loop runs), so the caller can try again.
pub(crate) fn style(window: &slint::Window) -> bool {
    let Some(hwnd) = hwnd(window) else {
        return false;
    };
    // Each attribute is best effort: an older Windows rejects the ones it does not know.
    set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1u32);
    set(hwnd, DWMWA_CAPTION_COLOR, colorref(CAPTION_RGB));
    set(hwnd, DWMWA_TEXT_COLOR, colorref(TEXT_RGB));
    set(hwnd, DWMWA_BORDER_COLOR, colorref(BORDER_RGB));
    true
}

fn set<T>(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: T) {
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            attribute,
            &value as *const T as *const _,
            std::mem::size_of::<T>() as u32,
        );
    }
}
