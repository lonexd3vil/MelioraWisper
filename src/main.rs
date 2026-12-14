#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! MelioraWisper, as a Tauri application.
//!
//! The window is a notch, not a panel: one transparent borderless frame, sized
//! to the card it draws, at the bottom of the display just above the Dock. The
//! pill grows from a 68 × 20 capsule to the options (106 × 34), to a live
//! waveform with ✓ and ✕ (360 × 84), to a notice (244 × 56); the native window
//! follows the card, bottom-anchored, so the notch never drifts.
//!
//! Rust owns everything that is not a pixel — the hotkey, the microphone, the
//! desktop bridge, and the paste keystroke. The card is `ui/`: HTML, CSS and one
//! canvas, rendered by the platform webview, driven by `wisper://` events and
//! answering with `invoke` commands. The token never enters the webview, so a
//! compromised page cannot reach the desktop with this app's credential.

// `core` still carries helpers no surface calls yet (the model mirror, the
// updater), so the module keeps its dead-code allowance while the app itself is
// checked strictly.
#[allow(dead_code)]
mod core;
#[cfg(target_os = "macos")]
mod fnkey;
mod host;
mod inputs;
mod settings;
mod tray;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

use crate::core::clipboard::ClipboardHistory;
use crate::core::dictation::{history_text, DictationManager, TurnPhase};
use crate::core::history::History;
use crate::core::session::ExtensionSession;
use crate::core::{DictationEvent, EventSink, SessionState, ShellEvent, UiEvent};

const PILL: &str = "pill";
const MENU: &str = "menu";
const SETTINGS: &str = "settings";
const SETTINGS_SIZE: (f64, f64) = (980., 660.);

/// The gap above the Dock, and what to assume when the host cannot measure it.
const GAP_ABOVE_DOCK: f32 = 10.;
/// The pill's window on a Mac: one fixed transparent stage, bigger than the
/// largest card plus the microphone pill. The card animates inside it, so no
/// shape change ever resizes the native frame mid-animation.
#[cfg(target_os = "macos")]
const STAGE: (f64, f64) = (480., 300.);
#[cfg(not(target_os = "macos"))]
const STAGE: (f64, f64) = (68., 20.);

/// The card's largest corner: the notice, before the text size is applied.
const MENU_WIDTH: f64 = 232.;
const MENU_HEIGHT: f64 = 186.;

/// The staged words a ✓ or Enter pastes, and the app the turn started in.
///
/// The words are kept here, in Rust, rather than in the page: the page draws
/// them, but the paste is a keystroke into another application and that
/// decision never leaves this process.
#[derive(Default)]
struct Turn {
    interim: String,
    polished: String,
    app: String,
    pasted: bool,
    fallback: bool,
    chunked: bool,
    long: bool,
    seconds: f32,
    fixes: u32,
}

struct Wisper {
    dictation: Arc<DictationManager>,
    store: PathBuf,
    sink: EventSink,
    turn: Mutex<Turn>,
    tray: Mutex<Option<tauri::tray::TrayIcon>>,
    hotkey: Mutex<String>,
    /// The desktop's state sentence, kept here because the Settings window
    /// prints it and must not derive its own answer.
    status: Mutex<(String, bool)>,
    /// The card's size in points, as the page last measured it. Moving the
    /// window to a display with a different scale factor keeps the *physical*
    /// size, so the pill would draw bigger or smaller there unless the logical
    /// size is re-applied after the move.
    card_size: Mutex<(f64, f64)>,
    text_scale: f32,
}

fn main() {
    // Menu-bar agent, not a Dock app: a dev `cargo run` should look like the
    // shipped bundle, which carries LSUIElement.
    host::hide_from_dock();

    let data_root = core::data_root();
    let store = core::store_dir();

    let (sender, receiver) = std::sync::mpsc::channel::<UiEvent>();
    let sink: EventSink = Arc::new(move |event| {
        let _ = sender.send(event);
    });

    // Both chords, registered and remembered in one place. Settings writes a
    // chord and asks for exactly this through HotkeysChanged.
    // An older build kept an engine id beside the hotkey that nothing here
    // could change and that overrode the engine chosen in Meliora. The desktop
    // owns that choice now, so the leftover is cleared once.
    let _ = core::models::write_stt_model(&store, "");
    // On a Mac the dictation key is fn, held to speak. It is not a setting: no
    // chord is registered and none can be chosen. Elsewhere the chords stand.
    #[cfg(target_os = "macos")]
    let hotkey_label = "fn".to_string();
    #[cfg(not(target_os = "macos"))]
    let hotkey_label = host::rebind(&store, sink.clone())
        .first()
        .map(|state| state.label.clone())
        .unwrap_or_default();

    let dictation = Arc::new(DictationManager::new(
        data_root.clone(),
        store.clone(),
        sink.clone(),
    ));

    let wisper = Arc::new(Wisper {
        dictation: dictation.clone(),
        store,
        sink: sink.clone(),
        turn: Mutex::new(Turn::default()),
        tray: Mutex::new(None),
        hotkey: Mutex::new(hotkey_label.clone()),
        status: Mutex::new(("Waiting for Meliora…".to_string(), false)),
        card_size: Mutex::new((34., 9.)),
        text_scale: host::text_scale(),
    });

    tauri::Builder::default()
        .manage(wisper.clone())
        .invoke_handler(tauri::generate_handler![
            ready,
            card,
            gesture,
            menu,
            quit,
            settings_snapshot,
            ext_config,
            ext_options,
            ext_set,
            save_hotkey,
            set_processed,
            set_style,
            set_input,
            dictionary_add,
            dictionary_remove,
            snippet_add,
            snippet_remove,
            set_category_style,
            undo_cancel,
            copy_result,
            open_accessibility,
            clear_histories,
            copy_clipboard,
            close_settings,
            drag_settings
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            install_tray(&handle, &wisper, &hotkey_label);
            // The fn key is read from the modifier flags, which the system only
            // reports to an app it trusts; ask once, then listen either way.
            #[cfg(target_os = "macos")]
            {
                if !fnkey::trusted() {
                    fnkey::request_trust();
                }
                fnkey::install(wisper.sink.clone());
            }
            open_pill(&handle, &wisper);
            open_menu(&handle);
            open_settings(&handle);

            // The core reports through its sink; this is the one thread that
            // turns those events into page events and OS work.
            spawn_core_pump(handle.clone(), wisper.clone(), receiver);
            spawn_hover_poll(handle.clone());

            // `MELIORA_WISPER_DEBUG` runs the pill without Meliora Desktop: no
            // bridge session, and one sample notice so the card's layout can be
            // checked on its own.
            if std::env::var_os("MELIORA_WISPER_DEBUG").is_some() {
                let handle = handle.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(500));
                    let _ = handle.emit(
                        "wisper://notice",
                        json!({
                            "text": "Debug notice: the pill grows to fit this text, including at a large text size.",
                            "bad": false,
                        }),
                    );
                });
            } else {
                let session = Arc::new(ExtensionSession::new(data_root.clone(), sink.clone()));
                session.start();
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // The popover closes itself the moment it is not the frontmost
            // thing: a menu left behind on screen is a button nobody can use.
            if window.label() == MENU {
                if let tauri::WindowEvent::Focused(false) = event {
                    let _ = window.hide();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("MelioraWisper could not start");
}

// ---------- windows --------------------------------------------------------

/// The pill: transparent, borderless, always on top, and only as large as the
/// card it draws.
fn open_pill(handle: &AppHandle, wisper: &Arc<Wisper>) {
    let built = WebviewWindowBuilder::new(handle, PILL, WebviewUrl::App("index.html".into()))
        .title("MelioraWisper")
        .inner_size(STAGE.0, STAGE.1)
        .transparent(true)
        .decorations(false)
        .resizable(false)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(false)
        // The pill is deliberately non-activating. Without this, the first
        // click after another app is frontmost only activates Wisper and is
        // swallowed by the webview, so History/Settings appear dead until a
        // second click. The page must receive that first mouse-up itself.
        .accept_first_mouse(true)
        .visible(false)
        .build();
    let Ok(window) = built else {
        eprintln!("meliora-wisper: the pill window was refused");
        return;
    };
    if let Some(native) = host_window(&window) {
        host::clear_backdrop(&native);
    }
    host::remove_window_shadow();
    // Every Space, including the full-screen space of another app: a pill that
    // vanishes when the person switches windows is not a pill you can use.
    let _ = window.set_visible_on_all_workspaces(true);
    let _ = window.set_always_on_top(true);
    place(&window, STAGE.0, STAGE.1);
    // The stage is mostly empty: it takes the pointer only over the card.
    #[cfg(target_os = "macos")]
    let _ = window.set_ignore_cursor_events(true);
    let _ = window.show();
    let _ = wisper;
}

/// The menu-bar popover. It is drawn by the page, not by AppKit: an `NSMenu`
/// attached to the status item is presented from a zero-height frame on this
/// macOS and lands above the top of the screen, invisible.
fn open_menu(handle: &AppHandle) {
    let built = WebviewWindowBuilder::new(handle, MENU, WebviewUrl::App("menu.html".into()))
        .title("MelioraWisper")
        .inner_size(MENU_WIDTH, MENU_HEIGHT)
        .transparent(true)
        .decorations(false)
        .resizable(false)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(true)
        .accept_first_mouse(true)
        .visible(false)
        .build();
    let Ok(window) = built else {
        eprintln!("meliora-wisper: the menu window was refused");
        return;
    };
    if let Some(native) = host_window(&window) {
        host::clear_backdrop(&native);
    }
    host::remove_window_shadow();
}

fn install_tray(handle: &AppHandle, wisper: &Arc<Wisper>, hotkey_label: &str) {
    let built = TrayIconBuilder::with_id("wisper")
        .icon(tray::image())
        .icon_as_template(true)
        .tooltip(format!("MelioraWisper — {hotkey_label}"))
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                // The event's rect reaches us in whichever space the platform
                // reported; split it so the anchor is physical and unscaled.
                let (x, y, height) = match (rect.position, rect.size) {
                    (tauri::Position::Physical(position), tauri::Size::Physical(size)) => {
                        (position.x as f64, position.y as f64, size.height as f64)
                    }
                    (tauri::Position::Logical(position), tauri::Size::Logical(size)) => {
                        (position.x, position.y, size.height)
                    }
                    (position, size) => {
                        let position = position.to_physical(1.0);
                        let size = size.to_physical(1.0);
                        (position.x, position.y, size.height)
                    }
                };
                show_menu(tray.app_handle(), x, y, height);
            }
        })
        .build(handle);
    match built {
        Ok(item) => {
            if let Ok(mut slot) = wisper.tray.lock() {
                *slot = Some(item);
            }
        }
        Err(error) => {
            eprintln!("meliora-wisper: the menu-bar item was refused: {error}");
        }
    }
}

/// Place the popover under the item, from the rect the click itself carries:
/// the item's own frame is not available, and the rect is the only honest
/// anchor. Clamped so a menu-bar item at the right edge does not open a menu
/// half off the screen.
fn show_menu(handle: &AppHandle, x: f64, y: f64, height: f64) {
    let Some(menu) = handle.get_webview_window(MENU) else {
        return;
    };
    let scale = menu.scale_factor().unwrap_or(1.0).max(1.0);
    let mut left = x;
    if let Ok(Some(monitor)) = handle.primary_monitor() {
        let width = monitor.size().width as f64;
        let right = left + MENU_WIDTH * scale;
        if right > width {
            left = (width - MENU_WIDTH * scale).max(0.0);
        }
    }
    let _ = menu.set_position(PhysicalPosition::new(
        left as i32,
        (y + height).round() as i32,
    ));
    let _ = menu.show();
    let _ = menu.set_focus();
}

/// Settings and History: one window, two tabs, centred and movable.
///
/// It is a second window for the same reason it always was: the pill is a notch,
/// and a notch that grows into a panel is a different product. The page asks for
/// a snapshot and writes back through commands, so nothing it shows is derived
/// on its side.
fn open_settings(handle: &AppHandle) {
    let built =
        WebviewWindowBuilder::new(handle, SETTINGS, WebviewUrl::App("settings.html".into()))
            .title("MelioraWisper Settings")
            .inner_size(980., 660.)
            .min_inner_size(520., 420.)
            .transparent(true)
            .decorations(false)
            .resizable(true)
            .shadow(false)
            .skip_taskbar(true)
            .focused(true)
            .accept_first_mouse(true)
            .center()
            .visible(false)
            .build();
    let Ok(window) = built else {
        eprintln!("meliora-wisper: the settings window was refused");
        return;
    };
    let _ = window.set_position(tauri::Position::Physical(
        handle
            .primary_monitor()
            .ok()
            .flatten()
            .map(|monitor| {
                let size = monitor.size();
                let scale = monitor.scale_factor();
                tauri::PhysicalPosition::new(
                    ((size.width as f64 - 980. * scale) / 2.).round() as i32,
                    ((size.height as f64 - 660. * scale) / 2.).round() as i32,
                )
            })
            .unwrap_or(tauri::PhysicalPosition::new(0, 0)),
    ));
}

/// Bring the Settings window up on one tab. The tab is a page event, so the
/// window owns which tab is showing and can be opened by any of the three
/// ways in: the pill's clock and sliders, the menu, or a chord.
fn show_settings(handle: &AppHandle, tab: &str) {
    let Some(window) = handle.get_webview_window(SETTINGS) else {
        return;
    };
    let _ = window.emit("wisper://settings-tab", tab);
    // Open where the pill is. The pill follows the pointer, and the click that
    // asked for Settings has the pointer on it, so the display under the pointer
    // is the pill's. On a Mac the host places the frame itself (see
    // `host::center_on_pointer_screen`); elsewhere the pill's own monitor is used.
    #[cfg(target_os = "macos")]
    {
        let placed = host_window(&window)
            .map(|native| {
                host::center_on_pointer_screen(
                    native,
                    SETTINGS_SIZE.0 as f32,
                    SETTINGS_SIZE.1 as f32,
                )
            })
            .unwrap_or(false);
        if !placed {
            place_settings_on_pill_monitor(handle, &window);
        }
    }
    #[cfg(not(target_os = "macos"))]
    place_settings_on_pill_monitor(handle, &window);
    let _ = window.show();
    let _ = window.set_focus();
}

/// Centre Settings on the monitor the pill is on, in logical points: a position
/// in physical pixels is read at the scale of whichever display the window is
/// on now, which is the wrong one when the pill is on another display.
fn place_settings_on_pill_monitor(handle: &AppHandle, window: &WebviewWindow) {
    let Some(monitor) = handle
        .get_webview_window(PILL)
        .and_then(|pill| pill.current_monitor().ok().flatten())
    else {
        return;
    };
    let scale = monitor.scale_factor();
    let origin = monitor.position().to_logical::<f64>(scale);
    let size = monitor.size().to_logical::<f64>(scale);
    let _ = window.set_position(tauri::Position::Logical(tauri::LogicalPosition::new(
        origin.x + (size.width - SETTINGS_SIZE.0) / 2.,
        origin.y + (size.height - SETTINGS_SIZE.1) / 2.,
    )));
}

/// Move the pill onto the display the pointer is on, bottom-centred above the
/// Dock. The measurement is the host's: `visibleFrame` on macOS, the work area
/// on Windows.
/// Give the pill a new card shape, in one native step where the host allows
/// it.
///
/// A resize and then a move are two frames, and the window server commits
/// them separately: a growing pill drops its bottom edge and is pulled back
/// up, which reads as a lurch on every hover. The host sets the frame once;
/// only a platform that cannot answer falls back to the two calls.
fn resize(window: &WebviewWindow, width: f64, height: f64) {
    if let Some(native) = host_window(window) {
        if host::resize_above_dock(native, width as f32, height as f32) {
            return;
        }
    }
    let _ = window.set_size(LogicalSize::new(width, height));
    place(window, width, height);
}

fn place(window: &WebviewWindow, width: f64, height: f64) {
    if let Some(native) = host_window(window) {
        host::place_at_pointer(
            native,
            width as f32,
            height as f32,
            host::Placement::AboveDock,
        );
    }
}

#[cfg(target_os = "macos")]
fn host_window(window: &WebviewWindow) -> Option<host::HostWindow> {
    window.ns_window().ok().map(host::HostWindow::new)
}

#[cfg(target_os = "windows")]
fn host_window(window: &WebviewWindow) -> Option<host::HostWindow> {
    window
        .hwnd()
        .ok()
        .map(|handle| host::HostWindow::new(handle.0.cast()))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn host_window(_window: &WebviewWindow) -> Option<host::HostWindow> {
    None
}

// ---------- commands -------------------------------------------------------

/// What the page needs to draw its first frame: the chord's name, the user's
/// text size, and this build's version.
#[tauri::command]
fn ready(window: WebviewWindow, wisper: tauri::State<'_, Arc<Wisper>>) -> serde_json::Value {
    // The page's first call. If this never arrives the card did not run, which
    // is the one failure a transparent window cannot show you.
    #[cfg(debug_assertions)]
    eprintln!("meliora-wisper: the card is up");
    // The pointer may already be resting on the pill when the page comes up —
    // the poll has been running since setup, and its first `true` was emitted
    // before anything was listening. Answering the question here is what makes
    // the first hover of a session work, rather than the second.
    let hover = hover_now(
        &window,
        wisper.card_size.lock().map(|s| *s).unwrap_or((34., 9.)),
    );
    json!({
        "hotkey": wisper.hotkey.lock().map(|label| label.clone()).unwrap_or_default(),
        "scale": wisper.text_scale,
        "version": env!("CARGO_PKG_VERSION"),
        "hover": hover,
    })
}

/// Whether the pointer is on the pill right now. On a Mac that is the card
/// inside the stage (with a little slack, so the small resting pill is easy to
/// find); elsewhere the window is the card.
fn hover_now(window: &WebviewWindow, card: (f64, f64)) -> bool {
    let Some(native) = host_window(window) else {
        return false;
    };
    #[cfg(target_os = "macos")]
    {
        host::pointer_in_card(native, card.0, card.1, 9.).unwrap_or(false)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = card;
        host::pointer_inside(native).unwrap_or(false)
    }
}

/// The page measured its card and asks the window to be exactly that.
#[tauri::command]
fn card(window: WebviewWindow, width: f64, height: f64, wisper: tauri::State<'_, Arc<Wisper>>) {
    let width = width.clamp(40., 480.);
    let height = height.clamp(18., 300.);
    if let Ok(mut size) = wisper.card_size.lock() {
        *size = (width, height);
    }
    // On a Mac the window is the fixed stage and the size only says where the
    // card is, for the pointer test. Elsewhere the window is the card.
    #[cfg(not(target_os = "macos"))]
    resize(&window, width, height);
    #[cfg(target_os = "macos")]
    let _ = &window;
}

/// One gesture from the card: a click, a key, or the menu.
#[tauri::command]
fn gesture(verb: String, handle: AppHandle, wisper: tauri::State<'_, Arc<Wisper>>) {
    let state = wisper.inner().clone();
    match verb.as_str() {
        "dictate" => {
            record_target(&state);
            state.dictation.toggle();
        }
        "press" => {
            record_target(&state);
            state.dictation.press();
        }
        "release" => state.dictation.release(),
        "toggle" => {
            record_target(&state);
            state.dictation.toggle();
        }
        "commit" => commit(&handle, &state),
        "discard" => discard(&handle, &state),
        "history" => show_settings(&handle, "history"),
        "settings" => show_settings(&handle, "general"),
        "clear" => clear_history(&handle, &state),
        other => eprintln!("meliora-wisper: unknown gesture '{other}'"),
    }
}

/// A row from the drawn menu-bar popover.
#[tauri::command]
fn menu(item: String, handle: AppHandle, wisper: tauri::State<'_, Arc<Wisper>>) {
    if let Some(menu) = handle.get_webview_window(MENU) {
        let _ = menu.hide();
    }
    let state = wisper.inner().clone();
    match item.as_str() {
        "dictate" => {
            record_target(&state);
            state.dictation.toggle();
        }
        "history" => show_settings(&handle, "history"),
        "settings" => show_settings(&handle, "general"),
        "clear" => clear_history(&handle, &state),
        "quit" => handle.exit(0),
        // Esc closes the popover: the window is already hidden above.
        "close" => {}
        other => eprintln!("meliora-wisper: unknown menu item '{other}'"),
    }
}

/// Bring a cancelled long take back.
#[tauri::command]
fn undo_cancel(wisper: tauri::State<'_, Arc<Wisper>>) -> bool {
    wisper.dictation.undo_cancel()
}

/// Copy words shown on the result card. Copy only: nothing is pasted.
#[tauri::command]
fn copy_result(text: String) -> Result<(), String> {
    host::copy_text(&text)
}

/// Open the system's Accessibility pane, where the fn key is allowed.
#[tauri::command]
fn open_accessibility() {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
            .spawn();
    }
}

#[tauri::command]
fn quit(handle: AppHandle) {
    handle.exit(0);
}

// ---------- settings -------------------------------------------------------

/// The settings, read now, on the calling thread. For the commands that answer
/// with a snapshot after changing something.
fn snapshot_of(wisper: &Wisper) -> settings::Snapshot {
    let status = wisper
        .status
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let mut snapshot = settings::snapshot(
        &wisper.store,
        host::states(),
        status,
        env!("CARGO_PKG_VERSION"),
    );
    apply_fn(&mut snapshot);
    snapshot
}

/// Whether the dictation key is fn, and whether the system lets this app see it.
fn apply_fn(snapshot: &mut settings::Snapshot) {
    #[cfg(target_os = "macos")]
    {
        snapshot.fn_key = true;
        snapshot.fn_trusted = fnkey::trusted();
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = snapshot;
    }
}

/// The two tabs' whole content, read from disk at the moment it is asked for.
///
/// Async on purpose: a plain command runs on the main thread, and this reads
/// the history files from disk. The main thread is also what answers the
/// global shortcut, so a read there is a shortcut that does not respond.
#[tauri::command]
async fn settings_snapshot(
    wisper: tauri::State<'_, Arc<Wisper>>,
) -> Result<settings::Snapshot, String> {
    let status = wisper
        .status
        .lock()
        .map(|value| value.clone())
        .unwrap_or_default();
    let store = wisper.store.clone();
    let hotkeys = host::states();
    tauri::async_runtime::spawn_blocking(move || {
        let mut snapshot = settings::snapshot(&store, hotkeys, status, env!("CARGO_PKG_VERSION"));
        apply_fn(&mut snapshot);
        snapshot
    })
    .await
    .map_err(|error| error.to_string())
}

/// Record one captured chord and re-register both of them.
///
/// A chord the OS refuses is written and reported as `registered: false` — the
/// window shows that sentence rather than pretending the key works. Two chords
/// are still one setting: whichever the window hands over, the other keeps its
/// value, and both are registered again from the file so they can never both
/// answer one keypress.
/// What the desktop says this app is configured with, as last synced.
#[tauri::command]
fn ext_config() -> core::extconfig::ExtConfig {
    core::extconfig::current()
}

/// The choices that apply to this app, read from the desktop. [`provider`]
/// asks for one chat provider's models.
#[tauri::command]
async fn ext_options(
    provider: Option<String>,
    refresh: Option<bool>,
    wisper: tauri::State<'_, Arc<Wisper>>,
) -> Result<serde_json::Value, String> {
    let root = wisper.dictation.data_root().to_path_buf();
    tauri::async_runtime::spawn_blocking(move || {
        core::bridge::Bridge::connect(&root)
            .and_then(|bridge| {
                bridge.config_options(provider.as_deref().unwrap_or(""), refresh.unwrap_or(false))
            })
            .map_err(|error| error.message())
    })
    .await
    .map_err(|_| "Wisper could not ask Meliora Desktop.".to_string())?
}

/// Change one preference. The desktop validates it and keeps the one copy;
/// the answer is applied here at once so the window never shows a value the
/// desktop refused.
#[tauri::command]
async fn ext_set(
    patch: serde_json::Value,
    handle: AppHandle,
    wisper: tauri::State<'_, Arc<Wisper>>,
) -> Result<core::extconfig::ExtConfig, String> {
    let root = wisper.dictation.data_root().to_path_buf();
    let sink = wisper.sink.clone();
    let answered = tauri::async_runtime::spawn_blocking(move || {
        core::bridge::Bridge::connect(&root)
            .and_then(|bridge| bridge.put_config(&patch))
            .map_err(|error| error.message())
    })
    .await
    .map_err(|_| "Wisper could not ask Meliora Desktop.".to_string())??;
    if let Some(settings) = answered.get("settings") {
        if core::extconfig::apply(settings) {
            sink(UiEvent::Config);
        }
    }
    let _ = handle;
    Ok(core::extconfig::current())
}

/// Turns Processed Dictations on or off. Read per dictation, so the next one
/// follows it without a relaunch.
#[tauri::command]
fn set_processed(on: bool, wisper: tauri::State<'_, Arc<Wisper>>) -> Result<(), String> {
    core::models::write_processed(&wisper.store, on)
}

/// Makes a microphone the system's default input; the answer is the list as
/// the system now reports it.
#[tauri::command]
async fn set_input(id: u32) -> Result<Vec<inputs::InputRow>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        inputs::set_default(id)?;
        Ok(inputs::list())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn dictionary_add(
    from: Option<String>,
    to: String,
    wisper: tauri::State<'_, Arc<Wisper>>,
) -> Result<(), String> {
    let mut dictionary = core::dictionary::Dictionary::load(&wisper.store);
    dictionary.add(from.as_deref().unwrap_or(""), &to)?;
    dictionary.save(&wisper.store);
    Ok(())
}

#[tauri::command]
fn dictionary_remove(kind: String, index: usize, wisper: tauri::State<'_, Arc<Wisper>>) {
    let mut dictionary = core::dictionary::Dictionary::load(&wisper.store);
    if kind == "word" {
        dictionary.remove_word(index);
    } else {
        dictionary.remove_correction(index);
    }
    dictionary.save(&wisper.store);
}

#[tauri::command]
fn snippet_add(
    trigger: String,
    body: String,
    wisper: tauri::State<'_, Arc<Wisper>>,
) -> Result<(), String> {
    core::snippets::Snippets::load(&wisper.store).add(&trigger, &body)
}

#[tauri::command]
fn snippet_remove(index: usize, wisper: tauri::State<'_, Arc<Wisper>>) {
    core::snippets::Snippets::load(&wisper.store).remove(index);
}

/// The voice for one kind of app: personal messages, work messages, email, other.
#[tauri::command]
fn set_category_style(
    category: String,
    style: String,
    wisper: tauri::State<'_, Arc<Wisper>>,
) -> Result<(), String> {
    let category = core::polish::AppCategory::parse(&category)
        .ok_or_else(|| format!("no category \"{category}\""))?;
    core::models::write_category_style(&wisper.store, category, &style)
}

#[tauri::command]
fn set_style(style: String, wisper: tauri::State<'_, Arc<Wisper>>) -> Result<(), String> {
    core::models::write_style(&wisper.store, &style)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapturedChord {
    index: usize,
    key: String,
    ctrl: bool,
    cmd: bool,
    alt: bool,
    shift: bool,
}

#[tauri::command]
fn save_hotkey(
    chord: CapturedChord,
    handle: AppHandle,
    wisper: tauri::State<'_, Arc<Wisper>>,
) -> Result<settings::Snapshot, String> {
    #[cfg(target_os = "macos")]
    {
        let _ = (&chord, &handle, &wisper);
        return Err("On a Mac the dictation key is fn — hold it to speak.".to_string());
    }
    #[allow(unreachable_code)]
    let state = wisper.inner().clone();
    #[allow(unreachable_code)]
    let index = chord.index;
    let spec = core::hotkey::spec_for(&chord.key, chord.ctrl, chord.cmd, chord.alt, chord.shift)
        .ok_or_else(|| {
            "That keystroke needs a modifier and a letter, number or named key.".to_string()
        })?;
    core::hotkey::write_spec(&state.store, index, &spec)?;
    host::rebind(&state.store, state.sink.clone());
    // The tray tooltip and the pill's hint read the chord back from the
    // registration, so the new name arrives through the same path a launch uses.
    (state.sink)(UiEvent::Shell(ShellEvent::HotkeysChanged));
    let _ = handle.emit("wisper://hotkeys", &spec);
    Ok(snapshot_of(&wisper))
}

#[tauri::command]
fn clear_histories(handle: AppHandle, wisper: tauri::State<'_, Arc<Wisper>>) -> settings::Snapshot {
    let state = wisper.inner().clone();
    History::new(&state.store).clear();
    ClipboardHistory::new(&state.store).clear();
    notice(&handle, "History cleared", false);
    snapshot_of(&wisper)
}

/// Copy one clipboard-history row back onto the clipboard. Copy only: the
/// Settings window has the focus, so no keystroke is sent anywhere.
#[tauri::command]
fn copy_clipboard(index: usize, wisper: tauri::State<'_, Arc<Wisper>>) -> Result<(), String> {
    let history = ClipboardHistory::new(&wisper.store);
    let text = history
        .rows()
        .get(index)
        .cloned()
        .ok_or_else(|| "That row is gone.".to_string())?;
    host::copy_text(&text)
}

#[tauri::command]
fn close_settings(window: WebviewWindow) {
    let _ = window.hide();
}

/// Moving a borderless window. Tauri's drag-region attribute needs a window
/// permission this app does not hand to the page, so the drag is a command:
/// the page asks, the host moves the window that asked.
#[tauri::command]
fn drag_settings(window: WebviewWindow) {
    let _ = window.start_dragging();
}

// ---------- the turn -------------------------------------------------------

fn notice(handle: &AppHandle, text: &str, bad: bool) {
    let _ = handle.emit("wisper://notice", json!({ "text": text, "bad": bad }));
}

fn record_target(wisper: &Wisper) {
    host::refresh_frontmost();
    wisper.dictation.set_target(host::frontmost_app());
}

fn commit(handle: &AppHandle, wisper: &Arc<Wisper>) {
    match wisper.dictation.phase() {
        TurnPhase::Listening => wisper.dictation.finish(),
        TurnPhase::Polishing => {}
        _ => paste_current(handle, wisper),
    }
}

fn discard(handle: &AppHandle, wisper: &Arc<Wisper>) {
    match wisper.dictation.phase() {
        TurnPhase::Listening | TurnPhase::Polishing => wisper.dictation.cancel(),
        _ => {
            wisper.turn.lock().map(|mut t| t.polished.clear()).ok();
            notice(handle, "Nothing to discard", false);
        }
    }
}

fn clear_history(handle: &AppHandle, wisper: &Arc<Wisper>) {
    History::new(&wisper.store).clear();
    ClipboardHistory::new(&wisper.store).clear();
    notice(handle, "History cleared", false);
}

/// Paste the staged text into the app the turn started in.
///
/// Runs on a worker: bringing the target forward and sending the keystroke are
/// both blocking OS calls, and the card must keep painting while they happen.
/// Focus is waited for and its answer believed — a target that never comes
/// forward gets no keystroke, because typing into whichever window does have
/// focus is worse than leaving the words on the clipboard.
fn paste_current(handle: &AppHandle, wisper: &Arc<Wisper>) {
    let staged = {
        let Ok(mut turn) = wisper.turn.lock() else {
            return;
        };
        if turn.polished.trim().is_empty() {
            drop(turn);
            notice(handle, "Nothing to paste — dictate first", true);
            return;
        }
        if turn.pasted {
            return;
        }
        turn.pasted = true;
        (
            turn.polished.clone(),
            turn.interim.clone(),
            turn.app.clone(),
            turn.long,
            turn.seconds,
            turn.fallback,
            turn.fixes,
        )
    };
    let (text, interim, app, long, seconds, fallback, fixes) = staged;
    let store = wisper.store.clone();
    let sink = wisper.sink.clone();
    let dictation = wisper.dictation.clone();
    std::thread::spawn(move || {
        let delivered = host::bring_forward(&app, 700);
        std::thread::sleep(Duration::from_millis(90));
        // Words go to the field that has focus in the app the turn started in.
        // If that app has focus on something that takes no text, they are only
        // copied, and the card says so instead of typing into nothing.
        let takes_text = if delivered {
            host::focused_takes_text()
        } else {
            None
        };
        let paste = delivered && takes_text != Some(false);
        let inserted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            host::insert_text(&text, paste)
        }));
        let displaced = match inserted {
            Ok(Ok(displaced)) => displaced,
            Ok(Err(message)) => {
                sink(UiEvent::Dictation(DictationEvent::Failed { message }));
                return;
            }
            Err(_) => {
                sink(UiEvent::Dictation(DictationEvent::Failed {
                    message: "Wisper could not paste the words".to_string(),
                }));
                return;
            }
        };
        let mut history = History::new(&store);
        let before = history.rows.clone();
        let heard = interim.split_whitespace().count() as u32;
        let config = core::extconfig::current();
        let engine = if config.transcription_engine.is_empty() {
            config.default_engine
        } else {
            config.transcription_engine
        };
        history.push_full(
            history_text(&interim, &text),
            app.clone(),
            interim.trim().to_string(),
            fallback,
            engine,
            heard,
            seconds,
        );
        core::stats::Stats::record(
            &store,
            &before,
            &chrono::Local::now().format("%Y-%m-%d").to_string(),
            &app,
            u64::from(heard),
            u64::from(fixes),
        );
        ClipboardHistory::record(&store, displaced, &text);
        let _ = dictation.since_stop_requested();
        if delivered && !paste {
            sink(UiEvent::Dictation(DictationEvent::NoTextbox { text }));
        } else if delivered {
            sink(UiEvent::Dictation(DictationEvent::Pasted {
                text,
                card: long,
            }));
        } else {
            sink(UiEvent::Dictation(DictationEvent::Failed {
                message: "Copied — the app did not come forward. Press ⌘V to paste.".to_string(),
            }));
        }
    });
}

// ---------- the core's events ----------------------------------------------

fn spawn_core_pump(
    handle: AppHandle,
    wisper: Arc<Wisper>,
    receiver: std::sync::mpsc::Receiver<UiEvent>,
) {
    std::thread::Builder::new()
        .name("wisper-pump".into())
        .spawn(move || {
            while let Ok(event) = receiver.recv() {
                on_core_event(&handle, &wisper, event);
            }
        })
        .ok();
}

/// The one place that decides what a turn means: what the page is told, and
/// what OS work it starts. The page never pastes; it asks for `commit`.
fn on_core_event(handle: &AppHandle, wisper: &Arc<Wisper>, event: UiEvent) {
    match &event {
        UiEvent::Dictation(DictationEvent::Listening) => {
            if let Ok(mut turn) = wisper.turn.lock() {
                *turn = Turn::default();
            }
        }
        UiEvent::Dictation(DictationEvent::Polishing { raw }) => {
            if let Ok(mut turn) = wisper.turn.lock() {
                turn.interim = raw.clone();
            }
            let manager = wisper.dictation.clone();
            let raw = raw.clone();
            // The polish is a blocking round trip to the Brain, so it runs on a
            // worker with the app the turn started in; the card keeps painting
            // and hears the answer as another event.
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
        UiEvent::Dictation(DictationEvent::Ready {
            raw,
            polished,
            app,
            fallback,
            chunked,
            long,
            seconds,
            fixes,
        }) => {
            if let Ok(mut turn) = wisper.turn.lock() {
                turn.interim = raw.clone();
                turn.polished = polished.clone();
                turn.app = app.clone();
                turn.pasted = false;
                turn.fallback = *fallback;
                turn.chunked = *chunked;
                turn.long = *long;
                turn.seconds = *seconds;
                turn.fixes = *fixes;
            }
            paste_current(handle, wisper);
        }
        UiEvent::Dictation(DictationEvent::Pasted { text, .. }) => {
            if let Ok(mut turn) = wisper.turn.lock() {
                turn.polished = text.clone();
                turn.app.clear();
            }
        }
        UiEvent::Dictation(DictationEvent::Cancelled { .. }) => {
            if let Ok(mut turn) = wisper.turn.lock() {
                turn.polished.clear();
            }
        }
        UiEvent::Session(session) => {
            // The one place that decides what the desktop's state is called.
            // The pill draws its own hint from the same values; Settings reads
            // this sentence instead of inventing one.
            let (text, bad) = match session {
                SessionState::Waiting => ("Waiting for Meliora…".to_string(), false),
                SessionState::Ready { .. } => ("Ready".to_string(), false),
                SessionState::HealthOnly { reason, error } => (
                    if error.is_empty() {
                        format!("Dictation closed ({reason})")
                    } else {
                        error.clone()
                    },
                    true,
                ),
                SessionState::Refused { message, .. } => (message.clone(), true),
            };
            if let Ok(mut status) = wisper.status.lock() {
                *status = (text, bad);
            }
        }
        UiEvent::Dictation(DictationEvent::Failed { message }) => {
            if let Ok(mut status) = wisper.status.lock() {
                *status = (message.clone(), true);
            }
        }
        // The key and the tray's Dictate are verbs for the turn, not only news
        // for the page: nothing else starts or ends a dictation from them, so
        // this is where they reach it. The target app is noted first, while the
        // app the person was in is still frontmost.
        UiEvent::Shell(ShellEvent::Press) => {
            eprintln!("meliora-wisper: key down");
            record_target(wisper);
            wisper.dictation.press();
        }
        UiEvent::Shell(ShellEvent::Release) => {
            eprintln!("meliora-wisper: key up");
            wisper.dictation.release();
        }
        UiEvent::Shell(ShellEvent::Toggle) => {
            record_target(wisper);
            wisper.dictation.toggle();
        }
        UiEvent::Shell(ShellEvent::ShowSettings) => show_settings(handle, "general"),
        UiEvent::Shell(ShellEvent::ShowHistory) => show_settings(handle, "history"),
        UiEvent::Shell(ShellEvent::HotkeysChanged) => {
            let states = host::states();
            if let Some(primary) = states.first() {
                if let Ok(mut label) = wisper.hotkey.lock() {
                    *label = primary.label.clone();
                }
                if let Ok(slot) = wisper.tray.lock() {
                    if let Some(item) = slot.as_ref() {
                        let _ =
                            item.set_tooltip(Some(format!("MelioraWisper — {}", primary.label)));
                    }
                }
            }
        }
        _ => {}
    }

    if matches!(event, UiEvent::Shell(ShellEvent::Quit)) {
        handle.exit(0);
        return;
    }
    // The page draws the pill from these: levels, interim words, the turn's
    // phase, and the session's gate.
    let _ = handle.emit("wisper://event", &event);
}

// ---------- hover ----------------------------------------------------------

/// Hover is polled, not trusted to the page's enter/leave events: this is a
/// non-activating window, and a pointer that leaves without the window ever
/// becoming key does not always produce a leave. The poll also keeps the pill
/// honest when the window is resized under the pointer by a shape change.
fn spawn_hover_poll(handle: AppHandle) {
    std::thread::Builder::new()
        .name("wisper-hover".into())
        .spawn(move || {
            #[cfg(not(target_os = "macos"))]
            let mut last: Option<bool> = None;
            #[cfg(target_os = "macos")]
            let mut last_over: Option<bool> = None;
            #[cfg(target_os = "macos")]
            let mut last_here: Option<(f64, f64)> = None;
            // The display the pill is sitting on, so a pointer that wanders to
            // another screen moves it once rather than on every frame.
            let mut last_monitor: Option<(i32, i32, u32, u32)> = None;
            loop {
                std::thread::sleep(Duration::from_millis(16));
                let Some(window) = handle.get_webview_window(PILL) else {
                    continue;
                };
                let native = host_window(&window);
                #[cfg(target_os = "macos")]
                {
                    let card = handle
                        .state::<Arc<Wisper>>()
                        .card_size
                        .lock()
                        .map(|size| *size)
                        .unwrap_or((34., 9.));
                    let over = hover_now(&window, card);
                    if last_over != Some(over) {
                        last_over = Some(over);
                        // Mouse events pass through the empty stage and are taken
                        // only over the card.
                        let _ = window.set_ignore_cursor_events(!over);
                        let _ = handle.emit("wisper://hover", over);
                    }
                    // Where the pointer is on the card, for the page's own hit
                    // test. Sent while it is over the card and once when it
                    // leaves, so no element is left lit.
                    let here = if over {
                        native
                            .and_then(host::pointer_local)
                            .map(|(x, y)| ((x * 2.).round() / 2., (y * 2.).round() / 2.))
                    } else {
                        None
                    };
                    if here != last_here {
                        last_here = here;
                        let (x, y) = here.unwrap_or((-1., -1.));
                        let _ = handle.emit("wisper://pointer", json!({ "x": x, "y": y }));
                    }
                    if over {
                        continue;
                    }
                }
                // The pointer is asked about from the host whenever it can
                // answer, because Tauri's own numbers mix spaces: the window
                // origin is in backing pixels while macOS reports the cursor in
                // points, so on a Retina display the two never overlapped and
                // the pill could not be hovered at all. The host compares its
                // own frame with its own cursor, which cannot disagree.
                #[cfg(not(target_os = "macos"))]
                {
                    let inside = match native.and_then(host::pointer_inside) {
                        Some(inside) => inside,
                        None => match (
                            window.outer_position(),
                            window.outer_size(),
                            handle.cursor_position(),
                        ) {
                            (Ok(position), Ok(size), Ok(cursor)) => host::inside_rect(
                                f64::from(position.x),
                                f64::from(position.y),
                                f64::from(size.width),
                                f64::from(size.height),
                                cursor.x,
                                cursor.y,
                            ),
                            _ => continue,
                        },
                    };
                    if last != Some(inside) {
                        last = Some(inside);
                        let _ = handle.emit("wisper://hover", inside);
                    }
                    if inside {
                        continue;
                    }
                }

                // Follow the pointer's display. The pill lives above every app,
                // but a display is its own arrangement of windows — a person
                // working on the second screen has no pill unless it moves
                // there. Hovering is left alone: the window is under the cursor
                // then, and moving it would chase the pointer that is opening
                // it.
                // The display under the pointer, again from the host when it
                // will say: `monitor_from_point` takes the same points-vs-pixels
                // cursor that the hit test used to get wrong, and a display
                // chosen by a mismatched coordinate is the wrong one on every
                // multi-monitor desk at a non-1x scale.
                let key = match host::pointer_screen() {
                    Some((x, y, width, height)) => (
                        x.round() as i32,
                        y.round() as i32,
                        width.round() as u32,
                        height.round() as u32,
                    ),
                    None => {
                        let Ok(cursor) = handle.cursor_position() else {
                            continue;
                        };
                        let Some(monitor) =
                            window.monitor_from_point(cursor.x, cursor.y).ok().flatten()
                        else {
                            continue;
                        };
                        (
                            monitor.position().x,
                            monitor.position().y,
                            monitor.size().width,
                            monitor.size().height,
                        )
                    }
                };
                if last_monitor == Some(key) {
                    continue;
                }
                last_monitor = Some(key);
                let (width, height) = if cfg!(target_os = "macos") {
                    STAGE
                } else {
                    handle
                        .state::<Arc<Wisper>>()
                        .card_size
                        .lock()
                        .map(|size| *size)
                        .unwrap_or((34., 9.))
                };
                // The card shape is re-applied on the way over: a display at
                // a different scale factor would otherwise draw the same card
                // larger or smaller than the one the page measured. AppKit's
                // window calls are main-thread-only; moving the pill to the
                // other display from this poll thread traps the process, so
                // the frame change is handed back to the event loop.
                let window = window.clone();
                if let Err(error) = handle.run_on_main_thread(move || {
                    resize(&window, width, height);
                    if !window.is_visible().unwrap_or(true) {
                        let _ = window.show();
                    }
                }) {
                    eprintln!("meliora-wisper: could not move the pill: {error}");
                }
            }
        })
        .ok();
}
