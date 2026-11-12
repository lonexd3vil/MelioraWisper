//! The GPUI half of the host.
//!
//! `host` knows the platform and nothing about the UI framework; this module is
//! the one place that turns a `gpui::Window` into the handle `host` takes. When
//! the iced front end lands it gets its own module of the same shape, and
//! `host.rs` does not change again.

use gpui::{px, size};

use crate::host::{self, HostWindow, Placement};

/// The native window behind a GPUI window, as the host wants it.
pub fn of(window: &gpui::Window) -> HostWindow {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let mut handle = std::ptr::null_mut();
    if let Ok(window_handle) = HasWindowHandle::window_handle(window) {
        match window_handle.as_raw() {
            #[cfg(target_os = "macos")]
            RawWindowHandle::AppKit(appkit) => {
                use objc2::msg_send;
                use objc2::runtime::AnyObject;

                let view = appkit.ns_view.as_ptr() as *mut AnyObject;
                let native: *mut AnyObject = unsafe { msg_send![view, window] };
                handle = native as *mut core::ffi::c_void;
            }
            #[cfg(target_os = "windows")]
            RawWindowHandle::Win32(win32) => {
                handle = win32.hwnd.get() as *mut core::ffi::c_void;
            }
            _ => {}
        }
    }
    let mouse = window.mouse_position();
    HostWindow::new(handle, window.scale_factor())
        .with_mouse(Some((mouse.x.into(), mouse.y.into())))
}

/// Move the window, then repair the renderer's cached backing scale.
///
/// GPUI re-reads the display's scale only from its own resize path, and the
/// move callback arrives before the crossing finishes — so the window can end
/// up 300pt wide on a 1x display while every quad is painted at 2x. A
/// one-point resize and back goes through that path after the window is really
/// on the new display. This is the renderer's repair, which is why it lives
/// here and not in `host`.
pub fn place(window: &mut gpui::Window, width: f32, height: f32, placement: Placement) -> bool {
    let moved = host::place_at_pointer(of(window), width, height, placement);
    if moved {
        window.resize(size(px(width), px(height + 1.0)));
        window.resize(size(px(width), px(height)));
    }
    moved
}

pub fn begin_cross(window: &gpui::Window) {
    host::begin_cross(of(window));
}

pub fn reveal(window: &gpui::Window) {
    host::reveal(of(window));
}

pub fn watch_scale(window: &gpui::Window) -> bool {
    host::watch_scale(of(window))
}

pub fn scale_mismatch(window: &gpui::Window) -> Option<(f32, f32)> {
    host::scale_mismatch(of(window))
}

pub fn on_pointer_display(window: &gpui::Window) -> bool {
    host::on_pointer_display(of(window))
}

pub fn pointer_over_card(window: &gpui::Window, width: f32, height: f32) -> bool {
    host::pointer_over_card(of(window), width, height)
}

pub fn set_click_through(window: &gpui::Window, through: bool) {
    host::set_click_through(of(window), through);
}
