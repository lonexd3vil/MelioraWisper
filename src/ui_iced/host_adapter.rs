//! The iced half of the host.
//!
//! `host` takes a `HostWindow`: a native handle plus the scale the renderer is
//! painting at. iced hands a window's handle to `window::run_with_handle` on the
//! window thread, so this module converts that handle and runs the host verbs
//! there. Nothing else in the app touches a raw pointer.

use iced::window::{self, raw_window_handle::WindowHandle};
use iced::Task;

use crate::host::{self, HostWindow, Placement};

/// The root `NSView`'s window (AppKit) or the `HWND`, as the host wants it.
pub fn of(handle: WindowHandle<'_>) -> HostWindow {
    use raw_window_handle::RawWindowHandle;

    let raw = handle.as_raw();
    let mut native = std::ptr::null_mut();
    match raw {
        #[cfg(target_os = "macos")]
        RawWindowHandle::AppKit(appkit) => {
            use objc2::msg_send;
            use objc2::runtime::AnyObject;

            let view = appkit.ns_view.as_ptr() as *mut AnyObject;
            let window: *mut AnyObject = unsafe { msg_send![view, window] };
            native = window as *mut core::ffi::c_void;
        }
        #[cfg(target_os = "windows")]
        RawWindowHandle::Win32(win32) => {
            native = win32.hwnd.get() as *mut core::ffi::c_void;
        }
        _ => {}
    }
    HostWindow::new(native, native_scale(native))
}

/// The backing scale of the window's screen. The host's scale probe is the only
/// consumer, and no iced API answers it on the window thread, so it is read from
/// AppKit directly.
#[cfg(target_os = "macos")]
fn native_scale(native: *mut core::ffi::c_void) -> f32 {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;

    if native.is_null() {
        return 1.0;
    }
    unsafe {
        let window = native as *mut AnyObject;
        let screen: *mut AnyObject = msg_send![window, screen];
        if screen.is_null() {
            return 1.0;
        }
        let scale: f64 = msg_send![screen, backingScaleFactor];
        scale as f32
    }
}

#[cfg(not(target_os = "macos"))]
fn native_scale(_native: *mut core::ffi::c_void) -> f32 {
    1.0
}

/// Run `f` with the window's handle, on the thread that owns it.
pub fn with<T, F>(id: window::Id, f: F) -> Task<T>
where
    T: Send + 'static,
    F: FnOnce(HostWindow) -> T + Send + 'static,
{
    window::run_with_handle(id, move |handle| f(of(handle)))
}

/// Move the pill above the Dock on the display the pointer is on, and take the
/// native shadow and corner radius off so the drawn card is the only edge.
pub fn prepare(id: window::Id, width: f32, height: f32) -> Task<()> {
    with(id, move |window| {
        host::place_at_pointer(window, width, height, Placement::AboveDock);
        host::remove_window_shadow();
    })
}

/// Re-place on a summon: the chord is pressed where the eyes are.
pub fn place(id: window::Id, width: f32, height: f32) -> Task<bool> {
    with(id, move |window| {
        host::place_at_pointer(window, width, height, Placement::AboveDock)
    })
}

/// Let clicks through whenever the pointer is off the card.
///
/// iced has a first-class flag for this, so the window never has to be asked for
/// its handle: `enable_mouse_passthrough` is the platform's own ignore-mouse
/// switch, the same one AppKit's `setIgnoresMouseEvents:` sets.
pub fn set_click_through(id: window::Id, through: bool) -> Task<()> {
    if through {
        window::enable_mouse_passthrough(id).map(|_: ()| ())
    } else {
        window::disable_mouse_passthrough(id).map(|_: ()| ())
    }
}

/// The main display's visible frame, in points, with a top-left origin:
/// `(width, height)`. The pill is placed by the host afterwards; this is only
/// for the frame it is *created* at, so the first frame is already in the right
/// place rather than jumping there.
#[cfg(target_os = "macos")]
pub fn primary_display() -> Option<(f32, f32)> {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use objc2_core_foundation::CGRect;

    unsafe {
        let screen: *mut AnyObject = msg_send![objc2::class!(NSScreen), mainScreen];
        if screen.is_null() {
            return None;
        }
        let frame: CGRect = msg_send![screen, frame];
        Some((frame.size.width as f32, frame.size.height as f32))
    }
}

#[cfg(not(target_os = "macos"))]
pub fn primary_display() -> Option<(f32, f32)> {
    None
}
