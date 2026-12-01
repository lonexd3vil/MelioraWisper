//! The fn key as the dictation key.
//!
//! macOS does not offer fn as a global shortcut: it is a modifier, reported only
//! as a change in the modifier flags. So the key is read from those changes — a
//! global monitor for events in other apps and a local one for events in this
//! app's own windows — and turned into the same press and release the shortcut
//! crate used to send. The global monitor needs the Accessibility permission
//! (Input Monitoring on newer systems); without it the OS delivers nothing, so
//! the caller asks [`trusted`] and tells the person what to allow.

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

/// Start listening for the fn key. Call once, on the main thread.
pub fn install(events: EventSink) {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags};

    fn on_flags(flags: NSEventModifierFlags, events: &EventSink) {
        let down = flags.contains(NSEventModifierFlags::Function);
        if DOWN.swap(down, Ordering::SeqCst) == down {
            return;
        }
        events(UiEvent::Shell(if down {
            ShellEvent::Press
        } else {
            ShellEvent::Release
        }));
    }

    let global_events = events.clone();
    let global = RcBlock::new(move |event: NonNull<NSEvent>| {
        let event = unsafe { event.as_ref() };
        on_flags(event.modifierFlags(), &global_events);
    });
    let monitor =
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged, &global);

    let local_events = events;
    let local = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        let flags = unsafe { event.as_ref() }.modifierFlags();
        on_flags(flags, &local_events);
        event.as_ptr()
    });
    let local_monitor = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::FlagsChanged, &local)
    };

    // The monitors live as long as the app. AppKit keeps the blocks it was
    // given; the tokens are leaked so nothing removes them.
    std::mem::forget(monitor);
    std::mem::forget(local_monitor);
    std::mem::forget(global);
    std::mem::forget(local);
}
