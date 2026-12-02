//! The fn key as the dictation key.
//!
//! macOS does not offer fn as a global shortcut: it is a modifier. The key is
//! read from the system's modifier state and turned into the same press and
//! release the shortcut crate used to send.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::core::{EventSink, ShellEvent, UiEvent};

/// Whether the fn key is currently down, as the last flags change said.
static DOWN: AtomicBool = AtomicBool::new(false);

/// Whether this process may observe keystrokes in other apps.
pub fn trusted() -> bool {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }
    unsafe { AXIsProcessTrusted() }
}

/// Ask the system to show its Accessibility prompt for this app.
pub fn request_trust() {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrustedWithOptions(options: *const AnyObject) -> bool;
    }
    unsafe {
        let key: *mut AnyObject = msg_send![
            objc2::class!(NSString),
            stringWithUTF8String: c"AXTrustedCheckOptional".as_ptr()
        ];
        let _ = key;
        let yes: *mut AnyObject = msg_send![objc2::class!(NSNumber), numberWithBool: true];
        let prompt: *mut AnyObject = msg_send![
            objc2::class!(NSString),
            stringWithUTF8String: c"AXTrustedCheckOptionPrompt".as_ptr()
        ];
        let options: *mut AnyObject = msg_send![
            objc2::class!(NSDictionary),
            dictionaryWithObject: yes,
            forKey: prompt
        ];
        let _ = AXIsProcessTrustedWithOptions(options);
    }
}

/// Start listening for the fn key. Call once.
///
/// The key is read by polling the system's modifier state, not through event
/// monitors. A monitor only hears other apps' keystrokes once the system has
/// granted Input Monitoring to *this* process, and for a build started from a
/// terminal the grant belongs to the terminal, so the monitor simply never
/// fired. The state query needs no permission at all and answers in
/// microseconds, so a short poll is exact and always works.
///
/// fn is also the flag the arrow, page, home/end, delete and function keys
/// raise while they are down (they live on the fn layer), so fn only counts
/// when none of those is held: pressing an arrow must not start a dictation.
pub fn install(events: EventSink) {
    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn CGEventSourceFlagsState(state_id: i32) -> u64;
        fn CGEventSourceKeyState(state_id: i32, key: u16) -> bool;
    }
    const HID_STATE: i32 = 1;
    const SECONDARY_FN: u64 = 0x0080_0000;
    // The arrow, page, home/end, delete and function keys raise this flag
    // together with fn; the fn key on its own never does.
    const NUMERIC_PAD: u64 = 0x0020_0000;
    // kVK_Function: the physical fn / globe key.
    const FN_KEY: u16 = 63;
    // Arrows, home/end, page up/down, forward delete, F1–F20.
    const FN_LAYER_KEYS: [u16; 31] = [
        123, 124, 125, 126, 115, 119, 116, 121, 117, 122, 120, 99, 118, 96, 97, 98, 100, 101, 109,
        103, 111, 105, 107, 113, 106, 64, 79, 80, 90, 114, 71,
    ];

    std::thread::Builder::new()
        .name("wisper-fn".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let flags = unsafe { CGEventSourceFlagsState(HID_STATE) };
            let layer = flags & NUMERIC_PAD != 0
                || FN_LAYER_KEYS
                    .iter()
                    .any(|key| unsafe { CGEventSourceKeyState(HID_STATE, *key) });
            let down = flags & SECONDARY_FN != 0
                && (!layer || unsafe { CGEventSourceKeyState(HID_STATE, FN_KEY) });
            if DOWN.swap(down, Ordering::SeqCst) == down {
                continue;
            }
            events(UiEvent::Shell(if down {
                ShellEvent::Press
            } else {
                ShellEvent::Release
            }));
        })
        .ok();
}
