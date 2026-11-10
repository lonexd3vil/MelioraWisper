//! MelioraWisper, as a native GPUI application.
//!
//! The window is a notch, not a panel: one fixed 300 × 64 transparent frame at
//! the bottom of the primary display, sitting just above the Dock, in which the
//! pill grows (64 × 18 at rest, 100 × 32 on hover, 168 × 38 recording, 232 × 52
//! for a notice). Settings and History open in their own window. The core owns the desktop bridge and the dictation turn;
//! this file only builds the objects, opens the window and carries events from
//! the core to the view.
//!
//! One routing rule lives here: the session announces a committed line as
//! `Polishing`, and the pump hands it to the dictation manager with the app the
//! turn started in, so polish can apply per-app style and the paste can return
//! focus to the right window. The socket pump never blocks on the Brain.

mod core;
mod host;
mod ui;

use std::sync::Arc;

use gpui::{
    point, px, size, App, AppContext, Application, Bounds, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions,
};

use crate::core::dictation::DictationManager;
use crate::core::session::ExtensionSession;
use crate::core::{DictationEvent, EventSink, ShellEvent, UiEvent};
use crate::ui::settings::Tab;

fn main() {
    Application::new()
        .with_assets(ui::icons::Icons)
        .run(|cx: &mut App| {
            // Menu-bar agent, not a Dock app: a dev `cargo run` should look
            // like the shipped bundle, which carries LSUIElement.
            host::hide_from_dock();

            let data_root = core::data_root();
            let store = core::store_dir();

            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
            let sink: EventSink = Arc::new(move |event| {
                let _ = sender.send(event);
            });

            // Both chords, registered and remembered in one place. Settings
            // writes a chord and asks for exactly this through HostKeysChanged,
            // so the pill and the window never hold different answers.
            let hotkeys = host::rebind(&store, sink.clone());
            let hotkey_label = hotkeys
                .first()
                .map(|state| state.label.clone())
                .unwrap_or_default();

            // A status item built before the run loop turns never gets a frame
            // (`rect()` stays 0 × 0 and nothing appears in the menu bar), and a
            // Dock-less agent with no menu-bar item has no way in at all. One
            // turn of the loop first, then build it. This runs on the main
            // thread, which AppKit requires for a status item.
            let tray_label = hotkey_label.clone();
            let tray_sink = sink.clone();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(400))
                    .await;
                if !host::install_tray(&tray_label, tray_sink) {
                    eprintln!(
                        "meliora-wisper: the menu-bar item was refused; the pill \
                         is the only way in"
                    );
                }
            })
            .detach();

            let dictation = Arc::new(DictationManager::new(
                data_root.clone(),
                store.clone(),
                sink.clone(),
            ));
            let session = Arc::new(ExtensionSession::new(data_root.clone(), sink.clone()));
            session.start(); // Bottom centre, clear of the Dock: the notch a dictation pill
                             // belongs in. The frame is transparent and the card draws itself,
                             // so no native corner or blur can leak past the capsule.
                             // The Dock's own height is the only way to sit *on* the Dock rather
                             // than a fixed distance above it: the old 128pt clearance was a
                             // guess at a tall Dock plus its magnification, and on a normal Dock
                             // it parked the pill halfway up the desktop. The host measures the
                             // Dock; a host that cannot is assumed to have a tall one, because a
                             // pill behind the Dock is drawn (alpha 1) and invisible.
            let dock = host::dock_inset().unwrap_or(ui::DOCK_FALLBACK);
            let bounds = {
                let display = cx.primary_display();
                let (x, y) = display
                    .map(|display| {
                        let bounds = display.bounds();
                        (
                            bounds.origin.x + bounds.size.width / 2.0 - px(ui::WINDOW_W / 2.0),
                            ui::pill_top(bounds.origin.y + bounds.size.height, px(dock)),
                        )
                    })
                    .unwrap_or((px(200.), px(600.)));
                Bounds::new(point(x, y), size(px(ui::WINDOW_W), px(ui::WINDOW_H)))
            };

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: false,
                show: true,
                kind: WindowKind::PopUp,
                is_resizable: false,
                is_minimizable: false,
                is_movable: true,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };

            let entity =
                std::rc::Rc::new(std::cell::RefCell::new(None::<gpui::Entity<ui::WisperApp>>));
            let created = {
                let entity = entity.clone();
                let core = ui::Core {
                    dictation: dictation.clone(),
                    store: store.clone(),
                };
                let chord_rows = hotkeys.clone();
                cx.open_window(options, move |_window, cx| {
                    let view =
                        cx.new(|cx| ui::WisperApp::new(core, sink.clone(), chord_rows.clone(), cx));
                    *entity.borrow_mut() = Some(view.clone());
                    view
                })
            };

            let Ok(window) = created else {
                eprintln!("meliora-wisper: the window could not open");
                return;
            };
            host::remove_window_shadow();
            let any_window: gpui::AnyWindowHandle = window.into();
            let Some(view) = entity.borrow().clone() else {
                eprintln!("meliora-wisper: the window was created without a view");
                return;
            };
            view.update(cx, |_view, _cx| {});

            // One pump for the whole app: the session announces a committed
            // line, the manager polishes it on a worker thread, the view
            // renders what comes back.
            let pump_dictation = dictation.clone();
            cx.spawn(async move |cx| {
                while let Some(event) = receiver.recv().await {
                    // A committed final carries the app the turn started in so
                    // the polish prompt can apply per-app style, and so a
                    // commit from the pill can return focus before pasting.
                    if let UiEvent::Dictation(DictationEvent::Polishing { raw }) = &event {
                        let raw = raw.clone();
                        let manager = pump_dictation.clone();
                        std::thread::spawn(move || {
                            let recorded = manager.target();
                            let app = if recorded.is_empty() {
                                host::frontmost_app()
                            } else {
                                recorded
                            };
                            manager.on_final(raw, app, false);
                        });
                    }
                    match event {
                        UiEvent::Shell(ShellEvent::Press) => {
                            host::unhide();
                            // The chord is pressed where the eyes are: bring
                            // the pill to that display before it speaks.
                            let _ = any_window.update(cx, |_, window, _| {
                                host::place_at_pointer(
                                    window,
                                    ui::WINDOW_W,
                                    ui::WINDOW_H,
                                    host::Placement::AboveDock,
                                )
                            });
                            let _ = view.update(cx, |view, cx| view.press(cx));
                        }
                        UiEvent::Shell(ShellEvent::Release) => {
                            let _ = view.update(cx, |view, cx| view.release(cx));
                        }
                        UiEvent::Shell(ShellEvent::Toggle) => {
                            host::unhide();
                            let _ = any_window.update(cx, |_, window, _| {
                                host::place_at_pointer(
                                    window,
                                    ui::WINDOW_W,
                                    ui::WINDOW_H,
                                    host::Placement::AboveDock,
                                )
                            });
                            let _ = view.update(cx, |view, cx| view.toggle(cx));
                        }
                        UiEvent::Shell(ShellEvent::ShowSettings) => {
                            host::unhide();
                            let _ =
                                view.update(cx, |view, cx| view.open_settings(Tab::General, cx));
                        }
                        UiEvent::Shell(ShellEvent::ShowHistory) => {
                            host::unhide();
                            let _ =
                                view.update(cx, |view, cx| view.open_settings(Tab::History, cx));
                        }
                        UiEvent::Shell(ShellEvent::ClearHistory) => {
                            let _ = view.update(cx, |view, cx| view.clear_history(cx));
                        }
                        UiEvent::Shell(ShellEvent::ShowMenu { x, y }) => {
                            host::unhide();
                            let _ = view.update(cx, |view, cx| view.open_menu(x, y, cx));
                        }
                        UiEvent::Shell(ShellEvent::Quit) => {
                            let _ = cx.update(|cx| cx.quit());
                        }
                        UiEvent::Shell(ShellEvent::HotkeysChanged) => {
                            let states = host::states();
                            if let Some(primary) = states.first() {
                                host::retitle_tray(&primary.label);
                            }
                            let _ = view.update(cx, |view, cx| view.set_hotkeys(states, cx));
                        }
                        other => {
                            let _ = view.update(cx, |view, cx| view.on_event(other, cx));
                        }
                    }
                }
            })
            .detach();
        });
}
