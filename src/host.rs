//! Host: the OS-facing half — hotkey, tray glyph, clipboard, paste, window
//! placement.
//!
//! Everything here is allowed to know the platform. Nothing here knows the
//! desktop's token: clipboard bytes and keystrokes are content, never
//! credentials. Insertion is the clipboard dance (save → copy → Cmd/Ctrl+V)
//! because it works in every app without an accessibility permission; the
//! dictation stays on the clipboard afterwards and the displaced text is
//! kept in the visible clipboard history.

use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;

use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::core::hotkey::{self, HotkeyState};
use crate::core::{EventSink, ShellEvent, UiEvent};

static MANAGER: OnceLock<MainThreadManager> = OnceLock::new();

/// On Windows the manager owns a hidden window, so the type is neither `Send`
/// nor `Sync`. It is only ever created and used on the main thread.
struct MainThreadManager(GlobalHotKeyManager);
// SAFETY: `install_hotkeys` is reached only through `rebind`, whose callers run
// on the main thread.
unsafe impl Send for MainThreadManager {}
unsafe impl Sync for MainThreadManager {}
static CURRENT: Mutex<Vec<HotKey>> = Mutex::new(Vec::new());
/// What the last registration actually did, for the pill and for Settings.
static HOTKEYS: Mutex<Vec<HotkeyState>> = Mutex::new(Vec::new());
static RECEIVER: Once = Once::new();

fn receiver(events: EventSink) {
    RECEIVER.call_once(move || {
        std::thread::Builder::new()
            .name("wisper-hotkey".into())
            .spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                while let Ok(event) = receiver.recv() {
                    // Hold-to-talk, like the product this mimics: pressing
                    // opens the mic, releasing closes it — and a quick second
                    // press keeps it open (hands-free). A tray click has no
                    // key held, so it toggles instead.
                    match event.state {
                        HotKeyState::Pressed => events(UiEvent::Shell(ShellEvent::Press)),
                        HotKeyState::Released => events(UiEvent::Shell(ShellEvent::Release)),
                    }
                }
            })
            .ok();
    });
}

/// Register every summon chord and forward presses to the window. One result
/// per chord, in the order given: the OS refusing a chord is a real state, and
/// Settings must be able to say which one it refused.
///
/// A rebind unregisters the previous chords first, so the old chord stops
/// working the moment the new one does — there is never a window in which both
/// respond to one keypress.
pub fn install_hotkeys(hotkeys: Vec<HotKey>, events: EventSink) -> Vec<bool> {
    let mut results = vec![false; hotkeys.len()];
    let manager = match MANAGER.get() {
        Some(manager) => &manager.0,
        None => {
            let manager = match GlobalHotKeyManager::new() {
                Ok(manager) => manager,
                Err(error) => {
                    eprintln!("meliora-wisper: the shortcut manager did not start: {error}");
                    return results;
                }
            };
            if MANAGER.set(MainThreadManager(manager)).is_err() {
                return results;
            }
            match MANAGER.get() {
                Some(manager) => &manager.0,
                None => return results,
            }
        }
    };
    let previous = std::mem::take(
        &mut *CURRENT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    );
    for hotkey in previous {
        let _ = manager.unregister(hotkey);
    }
    let mut registered = Vec::new();
    for (index, hotkey) in hotkeys.iter().enumerate() {
        match manager.register(*hotkey) {
            Ok(()) => {
                results[index] = true;
                registered.push(*hotkey);
            }
            Err(error) => {
                eprintln!("meliora-wisper: could not register {hotkey:?}: {error}");
            }
        }
    }
    *CURRENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = registered;
    receiver(events);
    results
}

/// Read both chords from `settings.json`, register them, and remember what to
/// show. Called at launch and whenever Settings saves a chord; both callers run
/// on the main thread, which the OS shortcut manager requires.
pub fn rebind(store: &std::path::Path, events: EventSink) -> Vec<HotkeyState> {
    let specs = hotkey::resolve_specs(store);
    let mut states: Vec<HotkeyState> = Vec::with_capacity(specs.len());
    let mut keys: Vec<HotKey> = Vec::new();
    let mut slots: Vec<usize> = Vec::new();
    for spec in &specs {
        if spec.trim().is_empty() {
            states.push(HotkeyState::unset());
            continue;
        }
        match hotkey::parse(spec) {
            Ok(parsed) => {
                let label = parsed.label();
                if states
                    .iter()
                    .any(|state| state.is_set() && state.label == label)
                {
                    states.push(HotkeyState {
                        spec: spec.clone(),
                        label,
                        detail: "The same chord as your other shortcut; only one is registered."
                            .to_string(),
                        registered: false,
                    });
                    continue;
                }
                keys.push(parsed.shortcut());
                slots.push(states.len());
                states.push(HotkeyState {
                    spec: spec.clone(),
                    label,
                    detail: "Registered system-wide".to_string(),
                    registered: true,
                });
            }
            Err(error) => states.push(HotkeyState {
                spec: spec.clone(),
                label: spec.clone(),
                detail: error,
                registered: false,
            }),
        }
    }
    let results = install_hotkeys(keys, events);
    for (slot, accepted) in slots.into_iter().zip(results) {
        states[slot].registered = accepted;
        if !accepted {
            states[slot].detail = "Another app already owns this shortcut.".to_string();
        }
    }
    *HOTKEYS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = states.clone();
    states
}

/// The chords from the last registration, for a view that has just been told
/// they changed.
pub fn states() -> Vec<HotkeyState> {
    HOTKEYS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// The native window the host acts on.
///
/// A platform handle and nothing else: placement, click-through and the Dock
/// inset never needed to know which renderer owns the frame, which is what lets
/// this module stay the same whoever draws the pixels.
#[derive(Clone, Copy)]
pub struct HostWindow {
    /// AppKit: the `NSWindow`. Win32: the `HWND`. Never dereferenced here
    /// without the platform `cfg` that gives it meaning.
    handle: *mut core::ffi::c_void,
}

impl HostWindow {
    pub fn new(handle: *mut core::ffi::c_void) -> Self {
        Self { handle }
    }

    #[cfg(target_os = "macos")]
    fn ns_window(&self) -> Option<*mut objc2::runtime::AnyObject> {
        let window = self.handle as *mut objc2::runtime::AnyObject;
        (!window.is_null()).then_some(window)
    }

    #[cfg(target_os = "windows")]
    fn hwnd(&self) -> *mut core::ffi::c_void {
        self.handle
    }
}

/// Where a window should sit when it opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Bottom-centred, clear of the Dock or taskbar — the pill's notch.
    AboveDock,
}

/// Move a window onto the display the pointer is on.
///
/// iced can create a window at a size and origin but cannot move one
/// afterwards, so this asks the host's window server directly: AppKit's
/// `setFrameOrigin`, Win32's `SetWindowPos`. The pointer is the only honest
/// answer to "which screen is the user on" — the primary display is where the
/// process launched, not where the eyes are. Returns false when the host will
/// not say, leaving the frame where it was.
/// The visible area of the screen under the pointer — the display minus the
/// menu bar and the Dock — in AppKit's points.
///
/// The pointer is the only honest answer to "which screen is the user on": the
/// primary display is where the process launched, not where the eyes are.
#[cfg(target_os = "macos")]
fn pointer_visible_frame() -> Option<objc2_core_foundation::CGRect> {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect};

    unsafe {
        let cursor: CGPoint = msg_send![class!(NSEvent), mouseLocation];
        let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
        if screens.is_null() {
            return None;
        }
        let count: usize = msg_send![screens, count];
        for index in 0..count {
            let screen: *mut AnyObject = msg_send![screens, objectAtIndex: index];
            if screen.is_null() {
                continue;
            }
            let frame: CGRect = msg_send![screen, frame];
            if cursor.x >= frame.origin.x
                && cursor.x < frame.origin.x + frame.size.width
                && cursor.y >= frame.origin.y
                && cursor.y < frame.origin.y + frame.size.height
            {
                // `visibleFrame` is the display minus the menu bar and the
                // Dock, so its origin.y is the Dock's height on this screen —
                // different on every monitor once the Dock is not at the
                // bottom of the primary one.
                return Some(msg_send![screen, visibleFrame]);
            }
        }
        None
    }
}

/// Move a window onto the display the pointer is on.
///
/// iced can create a window at a size and origin but cannot move one
/// afterwards, so this asks the host's window server directly: AppKit's
/// `setFrameOrigin`, Win32's `SetWindowPos`. Returns false when the host will
/// not say, leaving the frame where it was.
#[cfg(target_os = "macos")]
pub fn place_at_pointer(
    window: HostWindow,
    width: f32,
    _height: f32,
    placement: Placement,
) -> bool {
    use objc2::msg_send;
    use objc2_core_foundation::CGPoint;

    let Some(ns_window) = window.ns_window() else {
        return false;
    };
    let Some(visible) = pointer_visible_frame() else {
        return false;
    };
    unsafe {
        // The pill is anchored by its bottom edge, which is the window frame's
        // origin on this platform, so only the width enters the origin.
        let x = visible.origin.x + (visible.size.width - f64::from(width)) / 2.0;
        let y = match placement {
            Placement::AboveDock => visible.origin.y + f64::from(crate::GAP_ABOVE_DOCK),
        };
        let origin = CGPoint { x, y };
        let _: () = msg_send![ns_window, setFrameOrigin: origin];
        resync_drawable(ns_window);
    }
    // The scale repair that follows a crossing is the renderer's, not the
    // host's: a renderer caches the display's backing scale and re-reads it
    // only from its own resize path, so the UI that owns it does the one-point
    // resize and back. See `ui/host_window.rs`.
    true
}

/// Centre a window on the display the pointer is on, in one native frame.
///
/// Tauri's own `set_position` takes physical pixels converted with the scale
/// of the window's *current* display, so a window moved from a Retina laptop
/// screen to a 1× monitor landed half a screen away from where it was told —
/// "opens on the second display, but stops midway". AppKit's frames are in one
/// global point space with no per-display scale, so asking it directly is exact.
/// The window is also kept inside the display's usable area.
#[cfg(target_os = "macos")]
pub fn center_on_pointer_screen(window: HostWindow, width: f32, height: f32) -> bool {
    use objc2::msg_send;
    use objc2::runtime::Bool;
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};

    let Some(ns_window) = window.ns_window() else {
        return false;
    };
    let Some(visible) = pointer_visible_frame() else {
        return false;
    };
    let size = CGSize {
        width: f64::from(width).min(visible.size.width - 24.0).max(320.0),
        height: f64::from(height).min(visible.size.height - 24.0).max(320.0),
    };
    let frame = CGRect {
        origin: CGPoint {
            x: visible.origin.x + (visible.size.width - size.width) / 2.0,
            y: visible.origin.y + (visible.size.height - size.height) / 2.0,
        },
        size,
    };
    unsafe {
        let _: () = msg_send![ns_window, setFrame: frame, display: Bool::YES];
    }
    true
}

/// Resize a window to the pill's card shape and place it, as one frame.
///
/// This is one call on purpose. A resize followed by a move is two frames the
/// window server commits separately: AppKit holds a window's top-left corner
/// still while its size changes, so a pill growing from 22 to 34 points first
/// drops its bottom edge by 12 and is then pulled back up by the placement —
/// the card appears to lurch down and snap back on every hover, and the
/// reverse on the way out. Setting the whole frame at once keeps the bottom
/// edge above the Dock, which is the edge the pill is anchored by.
#[cfg(target_os = "macos")]
pub fn resize_above_dock(window: HostWindow, width: f32, height: f32) -> bool {
    use objc2::msg_send;
    use objc2::runtime::Bool;
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};

    let Some(ns_window) = window.ns_window() else {
        return false;
    };
    let Some(visible) = pointer_visible_frame() else {
        return false;
    };
    let size = CGSize {
        width: f64::from(width),
        height: f64::from(height),
    };
    let frame = CGRect {
        origin: CGPoint {
            x: visible.origin.x + (visible.size.width - size.width) / 2.0,
            y: visible.origin.y + f64::from(crate::GAP_ABOVE_DOCK),
        },
        size,
    };
    unsafe {
        let _: () = msg_send![ns_window, setFrame: frame, display: Bool::YES];
        resync_drawable(ns_window);
    }
    true
}

/// The same one-frame resize on Windows, where `SetWindowPos` takes position
/// and size together and there is no second step to get wrong.
#[cfg(target_os = "windows")]
pub fn resize_above_dock(window: HostWindow, width: f32, height: f32) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
    };

    let hwnd = window.hwnd();
    let mut cursor = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return false;
    }
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return false;
    }
    let work = info.rcWork;
    let scale = (f64::from(unsafe { GetDpiForWindow(hwnd) }) / 96.0).max(1.0);
    let width = f64::from(width) * scale;
    let height = f64::from(height) * scale;
    let x = f64::from(work.left) + (f64::from(work.right - work.left) - width) / 2.0;
    let y = f64::from(work.bottom) - height - f64::from(crate::GAP_ABOVE_DOCK) * scale;
    unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x as i32,
            y as i32,
            width as i32,
            height as i32,
            SWP_NOZORDER | SWP_NOACTIVATE,
        ) != 0
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn resize_above_dock(_window: HostWindow, _width: f32, _height: f32) -> bool {
    false
}

/// Rebuild the drawable for the display the window is on now.
///
/// GPUI 0.2.2 sizes its drawable inside `viewDidChangeBackingProperties`, and
/// AppKit fires that handler before `window.screen` reports the display the
/// window is moving to. Crossing from a 2x display to a 1x one therefore
/// leaves a 2x drawable under a 1x window: every quad is painted at double
/// size and clipped, and crossing back leaves the reverse. It reads as the
/// pill scrambling itself whenever the pointer changes screen.
///
/// The window has already moved by the time this runs, so asking the content
/// view to run that same handler again rebuilds the drawable from the screen it
/// is really on. Nothing is resized, so there is no frame to see.
#[cfg(target_os = "macos")]
fn resync_drawable(ns_window: *mut objc2::runtime::AnyObject) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    unsafe {
        let view: *mut AnyObject = msg_send![ns_window, contentView];
        if view.is_null() {
            return;
        }
        if responds_to_backing_change(view) {
            let _: () = msg_send![view, viewDidChangeBackingProperties];
        }
    }
}

/// Whether a point falls inside a rectangle, edges half-open.
///
/// Shared by the two platform hit tests so there is one answer to "inside" and
/// a test that pins it: a cursor on the top-left edge is inside, one on the
/// bottom-right edge is not, and none of the arithmetic is done twice.
pub fn inside_rect(x: f64, y: f64, width: f64, height: f64, px: f64, py: f64) -> bool {
    px >= x && py >= y && px < x + width && py < y + height
}

/// Whether the pointer is inside a window's frame, in one coordinate space.
///
/// This exists because Tauri's numbers are not one space. `outer_position`
/// reports the window origin in *backing pixels* while macOS reports the
/// cursor in *points*, and on a Retina display those differ by a factor of
/// two — so every hit test compared a doubled origin against an undoubled
/// cursor and answered "outside", and the pill never hovered. Asking AppKit
/// for both halves is the only version that cannot disagree with itself: the
/// frame and `NSEvent.mouseLocation` are points, origin bottom-left, y up.
///
/// Returns `None` when the host will not answer, so the caller can fall back
/// rather than treat silence as "outside".
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn pointer_inside(window: HostWindow) -> Option<bool> {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect};

    let ns_window = window.ns_window()?;
    unsafe {
        let cursor: CGPoint = msg_send![class!(NSEvent), mouseLocation];
        let frame: CGRect = msg_send![ns_window, frame];
        // A window being ordered out or minimised has no frame on screen to be
        // under; nothing is hovered.
        let visible: bool = msg_send![ns_window, isVisible];
        if !visible {
            return Some(false);
        }
        let _: *mut AnyObject = std::ptr::null_mut();
        Some(inside_rect(
            frame.origin.x,
            frame.origin.y,
            frame.size.width,
            frame.size.height,
            cursor.x,
            cursor.y,
        ))
    }
}

/// Whether the pointer is over the card drawn at the bottom-centre of the
/// window, give or take `margin` points.
///
/// The pill's window is a fixed stage, larger than any card, so that a card
/// growing or shrinking is only the page animating and the native frame never
/// moves under it. The stage is transparent, so only the card's own area may
/// take the pointer; the caller turns mouse events off everywhere else.
#[cfg(target_os = "macos")]
pub fn pointer_in_card(window: HostWindow, width: f64, height: f64, margin: f64) -> Option<bool> {
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect};

    let ns_window = window.ns_window()?;
    unsafe {
        let visible: bool = msg_send![ns_window, isVisible];
        if !visible {
            return Some(false);
        }
        let cursor: CGPoint = msg_send![class!(NSEvent), mouseLocation];
        let frame: CGRect = msg_send![ns_window, frame];
        let x = frame.origin.x + (frame.size.width - width) / 2.0;
        Some(inside_rect(
            x - margin,
            frame.origin.y - margin,
            width + margin * 2.0,
            height + margin * 2.0,
            cursor.x,
            cursor.y,
        ))
    }
}

/// The pointer in the window's own coordinates: points from its top-left
/// corner, the space the page lays out in. The page hit-tests with it itself,
/// because a non-activating window does not reliably get the moves that keep
/// CSS `:hover` current.
#[cfg(target_os = "macos")]
pub fn pointer_local(window: HostWindow) -> Option<(f64, f64)> {
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect};

    let ns_window = window.ns_window()?;
    unsafe {
        let cursor: CGPoint = msg_send![class!(NSEvent), mouseLocation];
        let frame: CGRect = msg_send![ns_window, frame];
        Some((
            cursor.x - frame.origin.x,
            frame.size.height - (cursor.y - frame.origin.y),
        ))
    }
}

/// The screen frame under the pointer, in points — the identity a caller
/// compares to know the pointer crossed displays.
#[cfg(target_os = "macos")]
pub fn pointer_screen() -> Option<(f64, f64, f64, f64)> {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect};

    unsafe {
        let cursor: CGPoint = msg_send![class!(NSEvent), mouseLocation];
        let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
        if screens.is_null() {
            return None;
        }
        let count: usize = msg_send![screens, count];
        for index in 0..count {
            let screen: *mut AnyObject = msg_send![screens, objectAtIndex: index];
            if screen.is_null() {
                continue;
            }
            let frame: CGRect = msg_send![screen, frame];
            if inside_rect(
                frame.origin.x,
                frame.origin.y,
                frame.size.width,
                frame.size.height,
                cursor.x,
                cursor.y,
            ) {
                return Some((
                    frame.origin.x,
                    frame.origin.y,
                    frame.size.width,
                    frame.size.height,
                ));
            }
        }
        None
    }
}

/// Windows answers both halves in physical pixels already, so this is the
/// same question asked with `GetCursorPos` and `GetWindowRect`.
#[cfg(target_os = "windows")]
pub fn pointer_inside(window: HostWindow) -> Option<bool> {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetWindowRect, IsWindowVisible,
    };

    let hwnd = window.hwnd();
    let mut cursor = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return None;
    }
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return Some(false);
    }
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    Some(inside_rect(
        f64::from(rect.left),
        f64::from(rect.top),
        f64::from(rect.right - rect.left),
        f64::from(rect.bottom - rect.top),
        f64::from(cursor.x),
        f64::from(cursor.y),
    ))
}

/// The monitor's work area under the pointer, in physical pixels.
#[cfg(target_os = "windows")]
pub fn pointer_screen() -> Option<(f64, f64, f64, f64)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let mut cursor = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return None;
    }
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let work = info.rcWork;
    Some((
        f64::from(work.left),
        f64::from(work.top),
        f64::from(work.right - work.left),
        f64::from(work.bottom - work.top),
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn pointer_inside(_window: HostWindow) -> Option<bool> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn pointer_screen() -> Option<(f64, f64, f64, f64)> {
    None
}

/// Whether this view is a GPUI content view, i.e. one that knows how to
/// rebuild its drawable for a new backing scale.
#[cfg(target_os = "macos")]
fn responds_to_backing_change(view: *mut objc2::runtime::AnyObject) -> bool {
    use objc2::msg_send;
    unsafe { msg_send![view, respondsToSelector: objc2::sel!(viewDidChangeBackingProperties)] }
}

/// Windows answer: the monitor under the cursor, in physical pixels, with the
/// taskbar already excluded by `rcWork`.
#[cfg(target_os = "windows")]
pub fn place_at_pointer(window: HostWindow, width: f32, height: f32, placement: Placement) -> bool {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };

    let hwnd = window.hwnd();
    let mut cursor = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return false;
    }
    let monitor = unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return false;
    }
    let work = info.rcWork;
    let scale = (f64::from(unsafe { GetDpiForWindow(hwnd) }) / 96.0).max(1.0);
    let width = f64::from(width) * scale;
    let height = f64::from(height) * scale;
    let width_px = f64::from(work.right - work.left);
    let height_px = f64::from(work.bottom - work.top);
    let x = f64::from(work.left) + (width_px - width) / 2.0;
    let y = match placement {
        Placement::AboveDock => {
            f64::from(work.bottom) - height - f64::from(crate::GAP_ABOVE_DOCK) * scale
        }
    };
    let moved = unsafe {
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x as i32,
            y as i32,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
    moved != 0
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn place_at_pointer(
    _window: HostWindow,
    _width: f32,
    _height: f32,
    _placement: Placement,
) -> bool {
    false
}

/// How large the user has set the system text, as a ratio of the default
/// body size, so the pill's notice can grow with it. Read from AppKit's system
/// font size, which follows the text-size setting. Falls back to 1.0 when the
/// host will not say.
#[cfg(target_os = "macos")]
pub fn text_scale() -> f32 {
    use objc2::{class, msg_send};
    const DEFAULT_BODY_POINTS: f64 = 13.0;
    unsafe {
        // The system UI font size follows the user's text-size setting. AppKit
        // has no `preferredFontForTextStyle:` class method (that is UIKit), so
        // asking for it raises an Objective-C exception at startup.
        let points: f64 = msg_send![class!(NSFont), systemFontSize];
        (points / DEFAULT_BODY_POINTS).max(1.0) as f32
    }
}

#[cfg(not(target_os = "macos"))]
pub fn text_scale() -> f32 {
    1.0
}

/// Make this process a menu-bar agent: no Dock tile, no Cmd+Tab entry, no app
/// menu. The bundle declares `LSUIElement`, but a plain `cargo run` binary has
/// no bundle for the system to read that from, so the policy is also set at
/// runtime. Must run on the main thread, before the first window opens.
#[cfg(target_os = "macos")]
pub fn hide_from_dock() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        // NSApplicationActivationPolicyAccessory: the Dock tile and the app
        // switcher entry are gone, no menu bar is taken over, windows stay.
        let changed: bool = msg_send![app, setActivationPolicy: 1isize];
        if !changed {
            eprintln!("meliora-wisper: the system kept the regular activation policy");
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn hide_from_dock() {}

/// Remove AppKit's shadow around the blurred pill: the card paints its own
/// radius and rim, and a native shadow adds a second box behind it.
#[cfg(target_os = "macos")]
pub fn remove_window_shadow() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        if windows.is_null() {
            return;
        }
        let count: usize = msg_send![windows, count];
        for index in 0..count {
            let target: *mut AnyObject = msg_send![windows, objectAtIndex: index];
            if !target.is_null() {
                let _: () = msg_send![target, setHasShadow: false];
            }
        }
    }
}

/// Make the window itself invisible, so the drawn card is the only edge.
///
/// `transparent: true` only asks the renderer to clear with alpha; the window
/// keeps AppKit's opaque background and its own shadow, which showed as a dark
/// rectangle around the pill. Cleared here, the card is the whole surface.
pub fn clear_backdrop(window: &HostWindow) {
    #[cfg(target_os = "macos")]
    {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        let Some(target) = window.ns_window() else {
            return;
        };
        unsafe {
            let _: () = msg_send![target, setOpaque: false];
            let clear: *mut AnyObject = msg_send![class!(NSColor), clearColor];
            let _: () = msg_send![target, setBackgroundColor: clear];
            let _: () = msg_send![target, setHasShadow: false];
            let content: *mut AnyObject = msg_send![target, contentView];
            if !content.is_null() {
                let _: () = msg_send![content, setWantsLayer: true];
                let layer: *mut AnyObject = msg_send![content, layer];
                if !layer.is_null() {
                    let _: () = msg_send![layer, setOpaque: false];
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
    }
}

#[cfg(not(target_os = "macos"))]
pub fn remove_window_shadow() {}

/// Bring the app that was focused when the turn began back to the front.
///
/// A click on ✓ moves focus to the pill, and the paste keystroke follows
/// focus — so committing from a button has to give the target app its focus
/// back first. A name that looks like Wisper itself is refused: activating
/// our own window would paste the dictation into the pill.
pub fn activate_app(app: &str) {
    let name = app.trim();
    if name.is_empty() || name.to_ascii_lowercase().contains("wisper") {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let script = format!("tell application \"{}\" to activate", name.replace('"', ""));
        let _ = std::process::Command::new("osascript")
            .args(["-e", &script])
            .output();
    }
    #[cfg(target_os = "windows")]
    {
        // AppActivate matches a window title, so a process name is a
        // best-effort match. Empty on failure, never a wrong keystroke: the
        // paste still lands wherever focus already is.
        let script = format!(
            "(New-Object -ComObject WScript.Shell).AppActivate('{}')",
            name.replace('\'', "")
        );
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .output();
    }
}

/// Save the clipboard, copy `text`, send the paste keystroke — and leave the
/// dictation on the clipboard so it can be pasted again anywhere. The
/// displaced content is returned so the caller can keep it in the visible
/// clipboard history; nothing is silently lost, nothing is silently restored
/// over the dictation. An honest sentence names whichever step failed; a
/// failed keystroke still leaves the dictation on the clipboard for a manual
/// paste.
///
/// [deliver] is whether the target app actually came forward. With it false the
/// text is still copied and kept in the history — the person can paste it
/// themselves — but no keystroke is sent, because a keystroke with the wrong
/// window focused types the dictation into someone else's document, which is
/// worse than not pasting at all.
pub fn insert_text(text: &str, deliver: bool) -> Result<Option<String>, String> {
    let saved = read_clipboard();
    write_clipboard(text).map_err(|e| format!("Wisper could not copy the dictation: {e}"))?;
    if !deliver {
        return Ok(saved);
    }
    // Give the clipboard a beat to settle before the keystroke lands.
    std::thread::sleep(Duration::from_millis(60));
    send_paste().map_err(|error| {
        format!(
            "Wisper could not send the paste keystroke ({error}) — the dictation is on your clipboard; paste it by hand."
        )
    })?;
    std::thread::sleep(Duration::from_millis(120));
    Ok(saved)
}

fn read_clipboard() -> Option<String> {
    arboard::Clipboard::new()
        .ok()
        .and_then(|mut clipboard| clipboard.get_text().ok())
}

/// Put text on the clipboard. Settings' Copy action: no keystroke follows, so
/// nothing is pasted into whatever has focus.
pub fn copy_text(text: &str) -> Result<(), String> {
    write_clipboard(text)
}

fn write_clipboard(text: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text.to_string()))
        .map_err(|e| e.to_string())
}

/// Send the paste keystroke: Cmd+V on macOS, Ctrl+V elsewhere.
///
/// macOS posts the key itself instead of going through `enigo`, whose backend
/// resolves `Key::Unicode('v')` against the text input source
/// (`TSMGetInputSourceProperty`). TSM asserts it is on the main queue, and this
/// runs on the paste worker — the assertion is a SIGTRAP, which takes the whole
/// process down *before* any keystroke is posted. Every crash report this app
/// has written carries that frame, and because the clipboard is written first,
/// the person is left with the dictation on the clipboard and no app to paste
/// into. A CoreGraphics keyboard event with the Command flag asks the window
/// server to deliver Cmd+V to whatever is focused, consults neither the input
/// source nor the keyboard layout, and is safe from the worker that has already
/// waited for the target's focus.
fn send_paste() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        macos_key::post_command(macos_key::ANSI_V, true)?;
        // A real keyboard holds a key for tens of milliseconds; an app that
        // debounces transitions arriving in the same instant would see neither.
        std::thread::sleep(Duration::from_millis(12));
        macos_key::post_command(macos_key::ANSI_V, false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut enigo =
            enigo::Enigo::new(&enigo::Settings::default()).map_err(|e| e.to_string())?;
        use enigo::{Direction, Key, Keyboard};
        enigo
            .key(Key::Control, Direction::Press)
            .map_err(|e| e.to_string())?;
        enigo
            .key(Key::Unicode('v'), Direction::Click)
            .map_err(|e| e.to_string())?;
        enigo
            .key(Key::Control, Direction::Release)
            .map_err(|e| e.to_string())
    }
}

/// The macOS keystroke, as one CoreGraphics event pair.
#[cfg(target_os = "macos")]
mod macos_key {
    use std::ffi::c_void;

    /// `kVK_ANSI_V`: a virtual key code, which is what a physical key sends. It
    /// is layout-independent on purpose — the shortcut is matched on the
    /// Command flag plus this code, never on the character it produces.
    pub const ANSI_V: u16 = 0x09;

    /// `kCGHIDEventTap`: the event enters the stream where a real keyboard's
    /// would, so the focused app sees an ordinary Cmd+V.
    const HID_EVENT_TAP: u32 = 0;
    /// `kCGEventFlagMaskCommand`.
    const MASK_COMMAND: u64 = 1 << 20;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreateKeyboardEvent(
            source: *mut c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventSetFlags(event: *mut c_void, flags: u64);
        fn CGEventPost(tap: u32, event: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(value: *const c_void);
    }

    /// Post one Command-modified key transition. A null source is the default
    /// HID system state; the flag set on the event is what the shortcut reads.
    pub fn post_command(key: u16, down: bool) -> Result<(), String> {
        // SAFETY: the event is created, flagged, posted and released here and
        // kept nowhere, through plain CoreGraphics C entry points.
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null_mut(), key, down);
            if event.is_null() {
                return Err("CoreGraphics refused to build the key event".to_string());
            }
            CGEventSetFlags(event, MASK_COMMAND);
            CGEventPost(HID_EVENT_TAP, event);
            CFRelease(event.cast_const());
            Ok(())
        }
    }

    /// What an event actually carries, for the test that guards this module.
    /// Posting from a test would type into whatever app has focus, so the test
    /// reads the event instead: the crash this replaces happened while the
    /// event was being *built*, before anything was posted.
    #[cfg(test)]
    pub fn describe(key: u16, down: bool) -> (i64, u64) {
        extern "C" {
            fn CGEventGetIntegerValueField(event: *mut c_void, field: u32) -> i64;
            fn CGEventGetFlags(event: *mut c_void) -> u64;
        }
        /// `kCGKeyboardEventKeycode`.
        const KEYCODE_FIELD: u32 = 9;
        // SAFETY: as above, minus the post: the event is released here.
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null_mut(), key, down);
            assert!(!event.is_null(), "CoreGraphics built no key event");
            CGEventSetFlags(event, MASK_COMMAND);
            let read = (
                CGEventGetIntegerValueField(event, KEYCODE_FIELD),
                CGEventGetFlags(event),
            );
            CFRelease(event.cast_const());
            read
        }
    }
}

/// Wait, briefly, for [app] to become the frontmost app, and say whether it
/// did.
///
/// A click on ✓ hands focus to the pill before the paste keystroke is sent, and
/// the hand-back has to actually land before the keystroke goes out: otherwise
/// the paste rides focus that has not arrived yet and lands in the pill, or
/// nowhere the person meant, while the clipboard already holds the dictation.
///
/// Running out of time is **not** success. It used to be: the wait reported
/// true whether the target arrived or the clock expired, so a keystroke aimed
/// at an app that never came forward was sent anyway, into whatever had the
/// focus. An empty or self-referencing name is the "nothing to wait for" case
/// and still returns at once.
pub fn await_frontmost(app: &str, timeout_ms: u64) -> bool {
    let needle = app.trim().to_ascii_lowercase();
    if needle.is_empty() || needle.contains("wisper") {
        return true;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        let frontmost = frontmost_app().to_ascii_lowercase();
        if frontmost.contains(&needle) {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Bring [app] forward and wait for it, asking twice.
///
/// One activation can lose a race — with a window closing, a sheet being
/// dismissed, or another activation landing after ours — and a second ask
/// usually wins. Two bounded attempts keep a target that is not coming back
/// from holding a finished turn hostage; the answer tells the caller whether
/// the keystroke would land where the words came from.
pub fn bring_forward(app: &str, timeout_ms: u64) -> bool {
    if app.trim().is_empty() || app.to_ascii_lowercase().contains("wisper") {
        return true;
    }
    for _ in 0..2 {
        activate_app(app);
        if await_frontmost(app, timeout_ms) {
            return true;
        }
    }
    false
}

/// The frontmost app as the main thread last read it.
///
/// AppKit's answer is a main-thread property, so the main thread reads it — on
/// the pill's own poll tick, and again whenever a turn starts — and the workers
/// that need it read this. The direct read costs microseconds; the `osascript`
/// spawn it replaces cost 213 ms (five runs, 192–225), and the paste's focus
/// wait paid that price on *every* poll, which is where most of the wait went.
#[cfg(target_os = "macos")]
static FRONTMOST: Mutex<Option<String>> = Mutex::new(None);

/// Read the frontmost app from AppKit and remember it. A no-op off the main
/// thread, which cannot ask AppKit, and off macOS, which has no AppKit.
#[cfg(target_os = "macos")]
pub fn refresh_frontmost() {
    let Some(main) = objc2::MainThreadMarker::new() else {
        return;
    };
    let name = app_kit_frontmost(main);
    if name.is_empty() {
        return;
    }
    *FRONTMOST.lock().unwrap_or_else(|error| error.into_inner()) = Some(name);
}

#[cfg(not(target_os = "macos"))]
pub fn refresh_frontmost() {}

/// `NSWorkspace.sharedWorkspace.frontmostApplication.localizedName`, read on the
/// main thread. Empty when AppKit names no app, never a guess.
#[cfg(target_os = "macos")]
fn app_kit_frontmost(_main: objc2::MainThreadMarker) -> String {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;

    unsafe {
        let workspace: *mut AnyObject = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
        if workspace.is_null() {
            return String::new();
        }
        let running: *mut AnyObject = msg_send![workspace, frontmostApplication];
        if running.is_null() {
            return String::new();
        }
        let name: *mut AnyObject = msg_send![running, localizedName];
        if name.is_null() {
            return String::new();
        }
        let utf8: *const std::os::raw::c_char = msg_send![name, UTF8String];
        if utf8.is_null() {
            return String::new();
        }
        std::ffi::CStr::from_ptr(utf8)
            .to_string_lossy()
            .into_owned()
    }
}

/// The frontmost app name, for per-app style and for the paste's focus wait.
/// Best-effort: empty when the OS cannot answer, never a guess.
pub fn frontmost_app() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Some(name) = FRONTMOST
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            return name;
        }
        // No reading yet — before the first pill frame, say. This thread may be
        // the main one, in which case the answer is free; a worker falls back to
        // the query that always works.
        if let Some(main) = objc2::MainThreadMarker::new() {
            let name = app_kit_frontmost(main);
            if !name.is_empty() {
                *FRONTMOST.lock().unwrap_or_else(|error| error.into_inner()) = Some(name.clone());
            }
            return name;
        }
        osascript_frontmost()
    }
    #[cfg(target_os = "windows")]
    {
        // The focused window's owning process, via one PowerShell call.
        // Best-effort: empty when the OS cannot answer, never a guess.
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -Namespace W -Name U -MemberDefinition '[DllImport(\"user32.dll\")] public static extern IntPtr GetForegroundWindow(); [DllImport(\"user32.dll\")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);'; $h=[W.U]::GetForegroundWindow(); $p=0; [void][W.U]::GetWindowThreadProcessId($h,[ref]$p); (Get-Process -Id $p -ErrorAction SilentlyContinue).ProcessName",
            ])
            .output()
            .ok()
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        String::new()
    }
}

/// The slow way to ask which app is frontmost: a `System Events` spawn. Kept as
/// the fallback for a worker thread that has no cached answer, not as the path.
///
/// Bounded: `System Events` can wait on an Automation permission prompt that no
/// one will ever answer (a headless build machine, a locked session), and an
/// unbounded wait here held the paste's focus wait, and every test that reaches
/// it, for as long as the process lived. Past the limit the answer is "unknown",
/// the same empty string a failed query gives.
#[cfg(target_os = "macos")]
fn osascript_frontmost() -> String {
    use std::io::Read;
    use std::process::{Command, Stdio};

    const LIMIT: std::time::Duration = std::time::Duration::from_millis(1500);
    let Ok(mut child) = Command::new("osascript")
        .args(["-e", "tell application \"System Events\" to get name of first application process whose frontmost is true"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return String::new();
    };
    let deadline = std::time::Instant::now() + LIMIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return String::new();
            }
        }
    }
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut out);
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hit test that is off by a scale factor fails in exactly one way — it
    /// always says "outside" — so the rectangle rule is worth pinning on its
    /// own: the edges are half-open, and a frame at a non-zero origin is
    /// measured from that origin rather than from the screen.
    #[test]
    fn a_point_is_inside_a_frame_only_between_its_edges() {
        // The pill's real frame: origin bottom-left in points, 212 x 34.
        let (x, y, w, h) = (464.0, 96.0, 212.0, 34.0);
        assert!(inside_rect(x, y, w, h, 570.0, 110.0));
        assert!(inside_rect(x, y, w, h, x, y), "the top-left edge is inside");
        assert!(!inside_rect(x, y, w, h, x + w, y), "the far edge is not");
        assert!(!inside_rect(x, y, w, h, x, y + h));
        assert!(!inside_rect(x, y, w, h, 570.0, 130.5));
        // A cursor in the same *pixels* as the window's reversed origin is
        // outside, which is what the old physical-vs-points comparison was
        // really asking on a Retina display.
        assert!(!inside_rect(x, y, w, h, x / 2.0, y / 2.0));
    }

    /// The workers read the cached name instead of spawning anything, which is
    /// the whole point: the focus wait asks this every few milliseconds.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_cached_frontmost_app_is_read_without_asking_the_system() {
        *FRONTMOST.lock().unwrap_or_else(|error| error.into_inner()) =
            Some("CachedApp".to_string());
        let started = std::time::Instant::now();
        assert_eq!(frontmost_app(), "CachedApp");
        assert!(started.elapsed() < std::time::Duration::from_millis(5));
        *FRONTMOST.lock().unwrap_or_else(|error| error.into_inner()) = None;
    }

    /// A wait that runs out has to say so: the caller sends no keystroke on a
    /// false, because pasting into the wrong window is worse than not pasting.
    /// The query is a real `System Events` call, which is safe to make (it only
    /// reads the frontmost app's name) and is the only honest way to test this.
    #[test]
    fn a_wait_that_never_arrives_reports_false() {
        let started = std::time::Instant::now();
        assert!(!await_frontmost("MelioraNoSuchAppZzz", 150));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // Nothing to wait for is not a failure.
        assert!(await_frontmost("", 150));
        assert!(await_frontmost("MelioraWisper", 150));
    }

    /// The paste keystroke is built on the paste worker, which is where the
    /// previous implementation died: `enigo` resolved the key through the text
    /// input source, and TSM's main-queue assertion is a SIGTRAP, not a panic
    /// that `catch_unwind` could carry. Building the event from this thread
    /// proves the replacement asks nothing that needs the main queue.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_paste_keystroke_builds_off_the_main_thread() {
        let built = std::thread::spawn(|| {
            (
                macos_key::describe(macos_key::ANSI_V, true),
                macos_key::describe(macos_key::ANSI_V, false),
            )
        })
        .join()
        .expect("the keystroke thread finished");
        for (keycode, flags) in [built.0, built.1] {
            assert_eq!(keycode, i64::from(macos_key::ANSI_V));
            assert_ne!(flags & (1 << 20), 0, "the Command flag is what Cmd+V is");
        }
    }
}

/// Whether the focused control of the frontmost app takes text.
///
/// `Some(true)` for a text field, text area, combo box or search field;
/// `Some(false)` when something is focused that plainly does not (a button, a
/// list, a web page's body); `None` when the answer cannot be had (no
/// Accessibility permission, an app that publishes nothing, another OS). Only a
/// plain `Some(false)` stops a paste: an unknown focus is still pasted into,
/// because refusing to paste into an app that merely does not describe itself
/// would break the apps that matter most (Electron editors).
pub fn focused_takes_text() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};
        const SCRIPT: &str = r#"tell application "System Events"
  set p to first application process whose frontmost is true
  try
    return value of attribute "AXRole" of (value of attribute "AXFocusedUIElement" of p)
  on error
    return ""
  end try
end tell"#;
        let mut child = Command::new("osascript")
            .args(["-e", SCRIPT])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let deadline = std::time::Instant::now() + Duration::from_millis(1_500);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                _ => {
                    let _ = child.kill();
                    return None;
                }
            }
        }
        let output = child.wait_with_output().ok()?;
        if !output.status.success() {
            return None;
        }
        let role = String::from_utf8_lossy(&output.stdout).trim().to_string();
        classify_role(&role)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// What an Accessibility role says about taking text. Pure, so the table is
/// testable without a screen.
pub fn classify_role(role: &str) -> Option<bool> {
    match role {
        "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField" => Some(true),
        "AXButton" | "AXStaticText" | "AXImage" | "AXRow" | "AXOutline" | "AXTable" | "AXList"
        | "AXScrollArea" | "AXWebArea" | "AXToolbar" | "AXMenuItem" | "AXMenuBarItem"
        | "AXCheckBox" | "AXRadioButton" | "AXWindow" | "AXSplitGroup" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod focus_tests {
    use super::classify_role;

    #[test]
    fn text_controls_take_text_and_plain_ones_do_not() {
        assert_eq!(classify_role("AXTextArea"), Some(true));
        assert_eq!(classify_role("AXTextField"), Some(true));
        assert_eq!(classify_role("AXButton"), Some(false));
        assert_eq!(classify_role("AXWebArea"), Some(false));
        assert_eq!(classify_role(""), None);
        assert_eq!(classify_role("AXGroup"), None);
    }
}
