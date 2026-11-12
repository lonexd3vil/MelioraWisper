//! MelioraWisper, as a native iced application.
//!
//! The window is a notch, not a panel: one fixed 300 × 64 transparent frame at
//! the bottom of the display, just above the Dock, in which the pill grows from
//! a 68 × 20 capsule to a 244 × 56 notice. The core owns the desktop bridge and
//! the dictation turn; this file builds the objects, opens the window and hands
//! the core's events to the pill.
//!
//! The iced view lives in `src/ui_iced`: `wave.rs` is the tape's pure geometry,
//! `host_adapter.rs` turns an iced window handle into the handle `host` takes,
//! and `mod.rs` is the pill itself.

// The Settings/History window is the last surface still living in `src/ui`, and
// it is not compiled while it is ported onto iced. The core calls that only that
// window makes therefore look dead from this binary; they are not. Remove this
// allow with the port (see `docs/iced-migration.md`).

// The Settings and History surfaces are the last increment of the iced port
// (docs/iced-migration.md): the clipboard, history and model helpers exist for
// them, so `core` is the one module with no caller the compiler can see yet.
// The app, the pill and the host are checked for dead code.
#[allow(dead_code)]
mod core;
mod host;
mod ui_iced;

use std::sync::Arc;

use iced::window;
use iced::{Point, Size};

use crate::core::dictation::DictationManager;
use crate::core::session::ExtensionSession;
use crate::core::{EventSink, UiEvent};
use crate::ui_iced::{Message, Pill};

fn main() -> iced::Result {
    // Menu-bar agent, not a Dock app: a dev `cargo run` should look like the
    // shipped bundle, which carries LSUIElement.
    host::hide_from_dock();

    let data_root = core::data_root();
    let store = core::store_dir();

    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
    let sink: EventSink = Arc::new(move |event| {
        let _ = sender.send(event);
    });

    // Both chords, registered and remembered in one place. Settings writes a
    // chord and asks for exactly this through HotkeysChanged.
    let hotkeys = host::rebind(&store, sink.clone());
    let hotkey_label = hotkeys
        .first()
        .map(|state| state.label.clone())
        .unwrap_or_default();
    if !host::install_tray(&hotkey_label, sink.clone()) {
        eprintln!("meliora-wisper: the menu-bar item was refused; the pill is the only way in");
    }

    let dictation = Arc::new(DictationManager::new(
        data_root.clone(),
        store.clone(),
        sink.clone(),
    ));
    // `MELIORA_WISPER_DEBUG` runs the pill without Meliora Desktop: no bridge
    // session, and one sample notice so the pill's layout can be checked.
    if std::env::var_os("MELIORA_WISPER_DEBUG").is_some() {
        sink(UiEvent::Session(core::SessionState::Ready {
            capabilities: Vec::new(),
        }));
        sink(UiEvent::Dictation(core::DictationEvent::Failed {
            message:
                "Debug notice: the pill grows to fit this text, including at a large text size."
                    .to_string(),
        }));
    } else {
        let session = Arc::new(ExtensionSession::new(data_root.clone(), sink.clone()));
        session.start();
    }

    ui_iced::install(receiver);

    let core = ui_iced::Core { dictation, store };
    let pill = Pill::new(core, sink, hotkeys);

    iced::application("MelioraWisper", ui_iced::update, ui_iced::view)
        .theme(|_| ui_iced::clear_theme())
        .subscription(ui_iced::subscription)
        .window(window::Settings {
            transparent: true,
            decorations: false,
            level: window::Level::AlwaysOnTop,
            // Resizable, so the frame can be fitted to the card it draws. It
            // has no decorations, so there is no edge to drag.
            resizable: true,
            size: Size::new(ui_iced::WINDOW_W, ui_iced::WINDOW_H),
            // Bottom centre, clear of the Dock. The host re-places it on the
            // display the pointer is on the moment the window exists; this only
            // decides where the very first frame appears so it does not flash
            // somewhere else.
            position: window::Position::SpecificWith(|window, monitor| {
                Point::new(
                    (monitor.width - window.width) / 2.0,
                    monitor.height - window.height - 120.0,
                )
            }),
            ..window::Settings::default()
        })
        .antialiasing(true)
        .run_with(move || {
            // The window's id is only known once it exists; until then the host
            // cannot be told where to put it.
            let task = window::get_latest().map(Message::Window);
            (pill, task)
        })
}
