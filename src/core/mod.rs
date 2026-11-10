//! Core: everything that is not a pixel.
//!
//! The rule this module keeps: the core never touches a window. It reads the
//! desktop's discovery file, holds the single event socket, runs the dictation
//! state machine, and reports through `EventSink`. Pixels, focus and platform
//! handles stay in `src/ui` and `src/host.rs`.

pub mod bridge;
pub mod clipboard;
pub mod dictation;
pub mod dictionary;
pub mod history;
pub mod hotkey;
pub mod inserter;
pub mod polish;
pub mod recorder;
pub mod session;
pub mod snippets;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use tokio::runtime::{Builder, Runtime};

/// One event from the core to the view. The view never calls the desktop.
#[derive(Debug, Clone)]
pub enum UiEvent {
    Session(SessionState),
    Mic(MicState),
    Levels(LevelFrame),
    Interim(String),
    Dictation(DictationEvent),
    Shell(ShellEvent),
}

/// Whether the desktop can be used right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Waiting,
    HealthOnly { reason: String, error: String },
    Ready { capabilities: Vec<String> },
    Refused { code: String, message: String },
}

/// What Meliora Desktop says about its own microphone permission.
///
/// The microphone is the desktop's: only it can read the OS answer (TCC is per
/// bundle) and only it can raise the prompt. This is the state it reports, so
/// the pill can ask it to prompt when the permission is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MicState {
    /// No answer yet, or the desktop does not publish the state.
    #[default]
    Unknown,
    Granted,
    Undetermined,
    Denied,
}

/// One ~60 Hz meter frame, straight from `voiceLevel`. Post-AEC smoothed
/// values from the desktop's own UI — never recomputed here.
#[derive(Debug, Clone, Default)]
pub struct LevelFrame {
    pub rms: f32,
    pub bands: [f32; 5],
    pub is_speaking: bool,
}

/// Dictation turns, as the state machine sees them.
#[derive(Debug, Clone)]
pub enum DictationEvent {
    Listening,
    /// The turn switched between hold-to-talk and hands-free (a double
    /// press). The pill shows the locked state so nobody has to guess
    /// whether the mic is still open after the key came back up.
    HandsFree {
        on: bool,
    },
    Polishing {
        raw: String,
    },
    Ready {
        raw: String,
        polished: String,
        app: String,
        /// True when the Brain was unreachable and the deterministic
        /// dictionary cleanup inserted instead. The pill must say so.
        fallback: bool,
    },
    Pasted {
        text: String,
    },
    /// A clipboard-history row copied again from the History panel.
    /// Copy-only: the panel holds the focus, so no keystroke is sent.
    Copied {
        text: String,
    },
    Cancelled,
    Failed {
        message: String,
    },
}

/// Verbs from the menu bar / tray and the global hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellEvent {
    /// Hotkey pressed: hold to talk.
    Press,
    /// Hotkey released: stop, unless a second press upgraded the turn.
    Release,
    /// Tray "Dictate" or a click on the mic: start hands-free, or finish a
    /// live turn. No key is held, so this single verb must mean both.
    Toggle,
    ShowSettings,
    ShowHistory,
    ClearHistory,
    /// The menu-bar item was clicked: open the popover menu under it. The
    /// anchor is the status item's screen rect, which the click event carries —
    /// `TrayIcon::rect()` reports a zero-height frame, so it cannot be used.
    ShowMenu {
        x: i32,
        y: i32,
    },
    Quit,
}

pub type EventSink = Arc<dyn Fn(UiEvent) + Send + Sync + 'static>;

/// GPUI owns the main thread and its own executor; the voice socket gets a
/// dedicated worker pool so a slow desktop handshake can never stall a frame.
pub fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("wisper tokio runtime")
    })
}

/// Platform application-support root for the desktop's discovery file.
pub fn data_root() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join("Library/Application Support");
        }
        PathBuf::from("/tmp")
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(dir) = std::env::var("APPDATA") {
            return PathBuf::from(dir);
        }
        PathBuf::from(".")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        PathBuf::from(".")
    }
}

/// This app's own config dir: settings, dictionary, history.
pub fn store_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            let dir = PathBuf::from(home)
                .join("Library/Application Support/com.unravlerstudio.meliora.wisper");
            let _ = std::fs::create_dir_all(&dir);
            return dir;
        }
        PathBuf::from(".")
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(dir) = std::env::var("APPDATA") {
            let dir = PathBuf::from(dir).join("com.unravlerstudio.meliora.wisper");
            let _ = std::fs::create_dir_all(&dir);
            return dir;
        }
        PathBuf::from(".")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        PathBuf::from(".")
    }
}

/// Restrict a file to owner-only. Best-effort on Windows.
#[cfg(unix)]
pub fn restrict_file(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
pub fn restrict_file(_path: &std::path::Path) {}
