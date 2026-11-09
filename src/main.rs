//! MelioraWisper, as a native GPUI application.
//!
//! The window is the card: one 440px blurred surface that grows from the 96px
//! pill into the 498px panel when there is a transcript to show. The core owns
//! the desktop bridge and the dictation turn; this file only builds the
//! objects, opens the window and carries events from the core to the view.
//!
//! One routing rule lives here: the session announces a committed line as
//! `Polishing`, and the pump hands it to the dictation manager with the
//! frontmost app name so polish can apply per-app style. The socket pump never
//! blocks on the Brain.

mod core;
mod host;
mod ui;

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    point, px, size, App, Application, Bounds, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions,
};

use crate::core::dictation::{DictationHandle, DictationManager};
use crate::core::hotkey;
use crate::core::session::ExtensionSession;
use crate::core::{DictationEvent, EventSink, ShellEvent, UiEvent};

fn main() {
    Application::new()
        .with_assets(ui::icons::Icons)
        .run(|cx: &mut App| {
            let data_root = core::data_root();
            let store = core::store_dir();

            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<UiEvent>();
            let sink: EventSink = Arc::new(move |event| {
                let _ = sender.send(event);
            });

            let spec = hotkey::resolve_spec(&store);
            let (hotkey_label, hotkey_detail, registered) = match hotkey::parse(&spec) {
                Ok(parsed) => {
                    let label = parsed.label();
                    let registered = host::install_hotkey(parsed.shortcut(), sink.clone());
                    let detail = if registered {
                        "Registered system-wide".to_string()
                    } else {
                        "Another app already owns this shortcut.".to_string()
                    };
                    (label, detail, registered)
                }
                Err(error) => (spec.clone(), error, false),
            };
            let hotkey_label = hotkey::display_label(&hotkey_label);
            host::install_tray(&hotkey_label, sink.clone());

            let dictation = Arc::new(DictationManager::new(
                data_root.clone(),
                store.clone(),
                sink.clone(),
            ));
            let session = Arc::new(ExtensionSession::new(data_root.clone(), sink.clone()));
            session.start();

            let bounds = {
                let display = cx.primary_display();
                let (x, y) = display
                    .map(|display| {
                        let bounds = display.bounds();
                        (
                            bounds.origin.x + bounds.size.width / 2.0 - px(ui::WIDTH / 2.0),
                            bounds.origin.y + bounds.size.height * 0.14,
                        )
                    })
                    .unwrap_or((px(200.), px(120.)));
                Bounds::new(point(x, y), size(px(ui::WIDTH), px(ui::PILL_HEIGHT)))
            };

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: true,
                show: true,
                kind: WindowKind::PopUp,
                is_resizable: false,
                is_minimizable: false,
                is_movable: true,
                window_background: WindowBackgroundAppearance::Blurred,
                ..Default::default()
            };

            let entity =
                std::rc::Rc::new(std::cell::RefCell::new(None::<gpui::Entity<ui::WisperApp>>));
            let created = {
                let entity = entity.clone();
                let core = ui::Core {
                    dictation: dictation.clone(),
                    handle: DictationHandle {
                        manager: dictation.clone(),
                    },
                    store: store.clone(),
                };
                let label = hotkey_label.clone();
                let detail = hotkey_detail.clone();
                cx.open_window(options, move |window, cx| {
                    let view = cx.new(|cx| {
                        ui::WisperApp::new(core, sink.clone(), label, registered, detail, cx)
                    });
                    window.focus(&view.read(cx).focus);
                    *entity.borrow_mut() = Some(view.clone());
                    view
                })
            };

            let Ok(window) = created else {
                eprintln!("meliora-wisper: the window could not open");
                return;
            };
            host::remove_window_shadow();
            host::round_window_corners(ui::RADIUS);
            let any_window: gpui::AnyWindowHandle = window.into();
            let Some(view) = entity.borrow().clone() else {
                eprintln!("meliora-wisper: the window was created without a view");
                return;
            };
            view.update(cx, |view, _cx| {
                view.attach_window(any_window);
            });
            let focus = view.read(cx).focus.clone();
            let _ = any_window.update(cx, move |_, window, cx| {
                window
                    .on_focus_out(&focus, cx, |_, _, cx| {
                        if !host::pinned() && cx.windows().len() <= 1 {
                            eprintln!("meliora-wisper: focus out, hiding");
                            cx.hide();
                        }
                    })
                    .detach();
            });
            cx.activate(true);

            // One pump for the whole app: the session announces a committed
            // line, the manager polishes it on a worker thread, the view
            // renders what comes back.
            let pump_dictation = dictation.clone();
            cx.spawn(async move |cx| {
                while let Some(event) = receiver.recv().await {
                    // A committed final carries the frontmost app with it so
                    // the polish prompt can apply per-app style. The lookup
                    // shells out to the OS (osascript, PowerShell), so it runs
                    // on a worker thread — the socket pump never blocks on it
                    // and `on_final` only spawns the polish worker.
                    if let UiEvent::Dictation(DictationEvent::Polishing { raw }) = &event {
                        let raw = raw.clone();
                        let manager = pump_dictation.clone();
                        std::thread::spawn(move || {
                            let app = host::frontmost_app();
                            manager.on_final(raw, app);
                        });
                    }
                    match event {
                        UiEvent::Shell(ShellEvent::Summon) => {
                            let _ = cx.update(|cx| {
                                host::unhide();
                                cx.activate(true);
                            });
                            let _ = any_window.update(cx, |_, window, app| {
                                view.update(app, |view, cx| view.summon(window, cx));
                            });
                        }
                        UiEvent::Shell(ShellEvent::Release) => {
                            let _ = view.update(cx, |view, cx| view.release(cx));
                        }
                        UiEvent::Shell(ShellEvent::ShowSettings) => {
                            let _ = cx.update(|cx| {
                                host::unhide();
                                cx.activate(true);
                            });
                            let _ = view.update(cx, |view, cx| view.open_settings_public(cx));
                        }
                        UiEvent::Shell(ShellEvent::ShowHistory) => {
                            let _ = cx.update(|cx| {
                                host::unhide();
                                cx.activate(true);
                            });
                            let _ = view.update(cx, |view, cx| view.open_history_public(cx));
                        }
                        UiEvent::Shell(ShellEvent::ClearHistory) => {
                            let _ = view.update(cx, |view, cx| view.clear_history(cx));
                        }
                        UiEvent::Shell(ShellEvent::Quit) => {
                            let _ = cx.update(|cx| cx.quit());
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
