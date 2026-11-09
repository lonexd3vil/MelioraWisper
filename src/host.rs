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
use tray_icon::menu::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon, TrayIconBuilder};

use crate::core::{EventSink, ShellEvent, UiEvent};

static MANAGER: OnceLock<GlobalHotKeyManager> = OnceLock::new();
static CURRENT: Mutex<Option<HotKey>> = Mutex::new(None);
static RECEIVER: Once = Once::new();

fn receiver(events: EventSink) {
    RECEIVER.call_once(move || {
        std::thread::Builder::new()
            .name("wisper-hotkey".into())
            .spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                while let Ok(event) = receiver.recv() {
                    // Hold-to-talk, like the product this mimics: pressing
                    // opens the mic, releasing closes it. A click on the tray
                    // item only summons; there is no release, so the turn
                    // ends on silence, Enter or Esc instead.
                    match event.state {
                        HotKeyState::Pressed => events(UiEvent::Shell(ShellEvent::Summon)),
                        HotKeyState::Released => events(UiEvent::Shell(ShellEvent::Release)),
                    }
                }
            })
            .ok();
    });
}

/// Register the summon chord and forward presses to the window. A false
/// return is a real state: the OS refused the chord, and Settings must say so.
pub fn install_hotkey(hotkey: HotKey, events: EventSink) -> bool {
    let manager = match GlobalHotKeyManager::new() {
        Ok(manager) => manager,
        Err(error) => {
            eprintln!("meliora-wisper: the shortcut manager did not start: {error}");
            return false;
        }
    };
    if let Err(error) = manager.register(hotkey) {
        eprintln!("meliora-wisper: could not register the shortcut: {error}");
        return false;
    }
    if MANAGER.set(manager).is_err() {
        return false;
    }
    *CURRENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hotkey);
    receiver(events);
    true
}

/// Build the menu-bar item: Dictate, History, Settings, Clear History, Quit.
pub fn install_tray(hotkey_label: &str, events: EventSink) -> bool {
    let dictate = MenuItem::new("Dictate", true, None);
    let history = MenuItem::new("History", true, None);
    let settings = MenuItem::new("Settings…", true, None);
    let clear = MenuItem::new("Clear History", true, None);
    let quit = MenuItem::new("Quit MelioraWisper", true, None);
    let menu = Menu::new();
    if menu
        .append_items(&[&dictate, &history, &settings, &clear, &quit])
        .is_err()
    {
        return false;
    }

    let mut builder = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(format!("MelioraWisper — {hotkey_label}"));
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

    let dictate_id = dictate.id().clone();
    let history_id = history.id().clone();
    let settings_id = settings.id().clone();
    let clear_id = clear.id().clone();
    let quit_id = quit.id().clone();
    std::thread::Builder::new()
        .name("wisper-tray".into())
        .spawn(move || {
            let receiver = MenuEvent::receiver();
            while let Ok(event) = receiver.recv() {
                let command = if event.id == dictate_id {
                    Some(ShellEvent::Summon)
                } else if event.id == history_id {
                    Some(ShellEvent::ShowHistory)
                } else if event.id == settings_id {
                    Some(ShellEvent::ShowSettings)
                } else if event.id == clear_id {
                    Some(ShellEvent::ClearHistory)
                } else if event.id == quit_id {
                    Some(ShellEvent::Quit)
                } else {
                    None
                };
                if let Some(command) = command {
                    events(UiEvent::Shell(command));
                }
            }
        })
        .ok();

    std::mem::forget(tray);
    true
}

/// `MELIORA_WISPR_PIN=1` keeps the pill up when it loses focus, for
/// screenshots and devtools sessions.
pub fn pinned() -> bool {
    std::env::var("MELIORA_WISPR_PIN")
        .map(|value| value == "1")
        .unwrap_or(false)
}

/// Undo `cx.hide()` so a summon can actually show the pill again.
///
/// `cx.hide()` is an app hide, and GPUI only exposes `activate` — never a
/// self unhide. Without an explicit `unhideWithoutActivation` the app stays
/// hidden after the first dismiss and the hotkey looks dead even though the
/// receiver still fires. Must run on the main thread; the summon pump does.
#[cfg(target_os = "macos")]
pub fn unhide() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, unhideWithoutActivation];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn unhide() {}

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

#[cfg(not(target_os = "macos"))]
pub fn remove_window_shadow() {}

/// Round the native content view so the blur is clipped to the card radius.
#[cfg(target_os = "macos")]
pub fn round_window_corners(radius: f32) {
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
            let window: *mut AnyObject = msg_send![windows, objectAtIndex: index];
            if window.is_null() {
                continue;
            }
            let view: *mut AnyObject = msg_send![window, contentView];
            if view.is_null() {
                continue;
            }
            let _: () = msg_send![view, setWantsLayer: true];
            let layer: *mut AnyObject = msg_send![view, layer];
            if layer.is_null() {
                continue;
            }
            let _: () = msg_send![layer, setCornerRadius: radius as f64];
            let _: () = msg_send![layer, setMasksToBounds: true];
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn round_window_corners(_radius: f32) {}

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
pub fn insert_text(text: &str) -> Result<Option<String>, String> {
    let saved = read_clipboard();
    write_clipboard(text).map_err(|e| format!("Wisper could not copy the dictation: {e}"))?;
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

/// What is on the clipboard right now, if anything. Best-effort: `None`
/// when the OS cannot answer, never a guess.
pub fn peek_clipboard() -> Option<String> {
    read_clipboard()
}

/// Copy `text` to the clipboard without sending a keystroke. The History
/// panel uses this: it holds the focus, so a paste keystroke would land in
/// Wisper itself instead of the app the user means.
pub fn copy_text(text: &str) -> Result<(), String> {
    write_clipboard(text).map_err(|e| format!("Wisper could not copy to the clipboard: {e}"))
}

fn write_clipboard(text: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_text(text.to_string()))
        .map_err(|e| e.to_string())
}

fn send_paste() -> Result<(), String> {
    let mut enigo = enigo::Enigo::new(&enigo::Settings::default()).map_err(|e| e.to_string())?;
    use enigo::{Direction, Key, Keyboard};
    #[cfg(target_os = "macos")]
    {
        enigo
            .key(Key::Meta, Direction::Press)
            .map_err(|e| e.to_string())?;
        enigo
            .key(Key::Unicode('v'), Direction::Click)
            .map_err(|e| e.to_string())?;
        enigo
            .key(Key::Meta, Direction::Release)
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        enigo
            .key(Key::Control, Direction::Press)
            .map_err(|e| e.to_string())?;
        enigo
            .key(Key::Unicode('v'), Direction::Click)
            .map_err(|e| e.to_string())?;
        enigo
            .key(Key::Control, Direction::Release)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The frontmost app name, for per-app style. Best-effort: empty when the OS
/// cannot answer, never a guess.
pub fn frontmost_app() -> String {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("osascript")
            .args(["-e", "tell application \"System Events\" to get name of first application process whose frontmost is true"])
            .output()
            .ok()
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_glyph_is_a_mic_with_an_open_background() {
        assert!(glyph_sample(0.5, 0.40));
        assert!(glyph_sample(0.5, 0.72));
        assert!(!glyph_sample(0.05, 0.05));
        assert!(!glyph_sample(0.95, 0.05));
    }
}
