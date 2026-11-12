//! Host: the OS-facing half — hotkey, tray, clipboard, paste.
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
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::core::hotkey::{self, HotkeyState};
use crate::core::{EventSink, ShellEvent, UiEvent};

static MANAGER: OnceLock<GlobalHotKeyManager> = OnceLock::new();
static CURRENT: Mutex<Vec<HotKey>> = Mutex::new(Vec::new());
/// What the last registration actually did, for the pill and for Settings.
static HOTKEYS: Mutex<Vec<HotkeyState>> = Mutex::new(Vec::new());
static RECEIVER: Once = Once::new();

thread_local! {
    /// The menu-bar item, kept alive and reachable. `mem::forget` kept it alive
    /// but unreachable, so a rebind left the tooltip naming the chord from
    /// launch. Both the install and the retitle run on the main thread.
    static TRAY: std::cell::RefCell<Option<TrayIcon>> =
        const { std::cell::RefCell::new(None) };
}

/// Rename the menu-bar tooltip after a chord change.
pub fn retitle_tray(hotkey_label: &str) {
    TRAY.with(|slot| {
        if let Some(tray) = slot.borrow().as_ref() {
            let _ = tray.set_tooltip(Some(format!("MelioraWisper — {hotkey_label}")));
        }
    });
}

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
        Some(manager) => manager,
        None => {
            let manager = match GlobalHotKeyManager::new() {
                Ok(manager) => manager,
                Err(error) => {
                    eprintln!("meliora-wisper: the shortcut manager did not start: {error}");
                    return results;
                }
            };
            if MANAGER.set(manager).is_err() {
                return results;
            }
            match MANAGER.get() {
                Some(manager) => manager,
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

/// Build the menu-bar item. A left click opens the popover menu the view
/// draws; no native `NSMenu` is attached, because AppKit places that menu from
/// the status item's frame and this one reports zero height.
pub fn install_tray(hotkey_label: &str, events: EventSink) -> bool {
    let mut builder =
        TrayIconBuilder::new().with_tooltip(format!("MelioraWisper — {hotkey_label}"));
    if let Some(icon) = tray_icon() {
        builder = builder.with_icon_templated(icon);
    }
    let tray = match builder.build() {
        Ok(tray) => tray,
        Err(error) => {
            eprintln!("meliora-wisper: the menu-bar item was refused: {error}");
            return false;
        }
    };

    std::thread::Builder::new()
        .name("wisper-tray".into())
        .spawn(move || {
            let receiver = TrayIconEvent::receiver();
            while let Ok(event) = receiver.recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    rect,
                    ..
                } = event
                {
                    let (x, y) = logical_tray_anchor(
                        rect.position.x + f64::from(rect.size.width),
                        rect.position.y + f64::from(rect.size.height),
                    );
                    events(UiEvent::Shell(ShellEvent::ShowMenu { x, y }));
                }
            }
        })
        .ok();

    TRAY.with(|slot| *slot.borrow_mut() = Some(tray));
    true
}

/// Tray events carry physical pixels; GPUI window bounds are logical points.
/// On a Retina display the raw anchor is doubled, which pushed the menu to the
/// right edge of the screen. Convert at the OS boundary so the view can keep
/// placing windows in logical coordinates.
#[cfg(target_os = "macos")]
fn logical_tray_anchor(x: f64, y: f64) -> (i32, i32) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    let scale: f64 = unsafe {
        let screen: *mut AnyObject = msg_send![class!(NSScreen), mainScreen];
        if screen.is_null() {
            1.0
        } else {
            msg_send![screen, backingScaleFactor]
        }
    };
    let scale = scale.max(1.0);
    ((x / scale) as i32, (y / scale) as i32)
}

#[cfg(target_os = "windows")]
fn logical_tray_anchor(x: f64, y: f64) -> (i32, i32) {
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    let scale = (unsafe { GetDpiForSystem() } as f64 / 96.0).max(1.0);
    ((x / scale) as i32, (y / scale) as i32)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn logical_tray_anchor(x: f64, y: f64) -> (i32, i32) {
    (x as i32, y as i32)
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
#[cfg(target_os = "macos")]
pub fn place_at_pointer(
    window: HostWindow,
    width: f32,
    _height: f32,
    placement: Placement,
) -> bool {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect};

    let Some(ns_window) = window.ns_window() else {
        return false;
    };
    unsafe {
        // Both spaces are AppKit's: points, origin bottom-left, y up.
        let cursor: CGPoint = msg_send![class!(NSEvent), mouseLocation];
        let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
        if screens.is_null() {
            return false;
        }
        let count: usize = msg_send![screens, count];
        let mut chosen: *mut AnyObject = std::ptr::null_mut();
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
                chosen = screen;
                break;
            }
        }
        if chosen.is_null() {
            return false;
        }
        // `visibleFrame` is the display minus the menu bar and the Dock, so its
        // origin.y is the Dock's height on this screen — different on every
        // monitor once the Dock is not at the bottom of the primary one.
        let visible: CGRect = msg_send![chosen, visibleFrame];
        // The pill is anchored by its bottom edge, which is the window frame's
        // origin on this platform, so only the width enters the frame.
        let width = f64::from(width);
        let x = visible.origin.x + (visible.size.width - width) / 2.0;
        let y = match placement {
            Placement::AboveDock => visible.origin.y + f64::from(crate::ui_iced::GAP_ABOVE_DOCK),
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
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetMonitorInfoW, MonitorFromPoint, SetWindowPos, MONITORINFO,
        MONITOR_DEFAULTTONEAREST, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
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
            f64::from(work.bottom) - height - f64::from(crate::ui_iced::GAP_ABOVE_DOCK) * scale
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

/// A template glyph for the menu bar: a mic capsule drawn as alpha coverage.
/// The bundle icon cannot be used here: as a template image the system
/// renders alpha only, so a full-bleed icon becomes a black square.
fn tray_icon() -> Option<Icon> {
    const SIZE: u32 = 34;
    const SAMPLES: u32 = 4;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut covered = 0u32;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let px = (x as f32 + (sx as f32 + 0.5) / SAMPLES as f32) / SIZE as f32;
                    let py = (y as f32 + (sy as f32 + 0.5) / SAMPLES as f32) / SIZE as f32;
                    if glyph_sample(px, py) {
                        covered += 1;
                    }
                }
            }
            let alpha = ((covered * 255) / (SAMPLES * SAMPLES)) as u8;
            let index = ((y * SIZE + x) * 4) as usize;
            rgba[index] = 255;
            rgba[index + 1] = 255;
            rgba[index + 2] = 255;
            rgba[index + 3] = alpha;
        }
    }
    Icon::from_rgba(rgba, SIZE, SIZE).ok()
}

/// One sample of the glyph: a mic capsule centred at (0.5, 0.42) with a stand.
/// Pure so the shape is testable without an image.
fn glyph_sample(px: f32, py: f32) -> bool {
    let head = capsule(px, py, 0.5, 0.28, 0.5, 0.52, 0.10);
    let stand = capsule(px, py, 0.5, 0.52, 0.5, 0.72, 0.03)
        || capsule(px, py, 0.38, 0.72, 0.62, 0.72, 0.03);
    head || stand
}

fn distance(x: f32, y: f32, cx: f32, cy: f32) -> f32 {
    ((x - cx).powi(2) + (y - cy).powi(2)).sqrt()
}

fn capsule(x: f32, y: f32, x1: f32, y1: f32, x2: f32, y2: f32, radius: f32) -> bool {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let length_sq = dx * dx + dy * dy;
    let t = if length_sq == 0.0 {
        0.0
    } else {
        (((x - x1) * dx + (y - y1) * dy) / length_sq).clamp(0.0, 1.0)
    };
    distance(x, y, x1 + dx * t, y1 + dy * t) <= radius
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
#[cfg(target_os = "macos")]
fn osascript_frontmost() -> String {
    std::process::Command::new("osascript")
        .args(["-e", "tell application \"System Events\" to get name of first application process whose frontmost is true"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn the_tray_glyph_is_a_mic_with_an_open_background() {
        assert!(glyph_sample(0.5, 0.40));
        assert!(glyph_sample(0.5, 0.72));
        assert!(!glyph_sample(0.05, 0.05));
        assert!(!glyph_sample(0.95, 0.05));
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
