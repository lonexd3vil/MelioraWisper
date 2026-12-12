//! Core: everything that is not a pixel.
//!
//! The rule this module keeps: the core never touches a window. It reads the
//! desktop's discovery file, holds the single event socket, runs the dictation
//! state machine, and reports through `EventSink`. Pixels, focus and platform
//! handles stay in `src/main.rs`, `src/host.rs` and the card in `ui/`.

pub mod bridge;
pub mod clipboard;
pub mod dictation;
pub mod dictionary;
pub mod engines;
pub mod extconfig;
pub mod context_backfill;
pub mod history;
pub mod hotkey;
pub mod insights;
pub mod inserter;
pub mod models;
pub mod polish;
pub mod recorder;
pub mod retry;
pub mod segments;
pub mod session;
pub mod snippets;
pub mod vad;
pub mod stats;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use serde::Serialize;
use tokio::runtime::{Builder, Runtime};

/// One event from the core to the view. The view never calls the desktop.
///
/// Serialized for the webview as `{"kind": "levels", …}` and friends: the page
/// draws these, it does not reinterpret them.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UiEvent {
    Session(SessionState),
    Levels(LevelFrame),
    Interim {
        text: String,
    },
    Dictation(DictationEvent),
    Shell(ShellEvent),
    /// The desktop changed (or first told us) this app's configuration.
    Config,
}

/// Whether the desktop can be used right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum SessionState {
    Waiting,
    HealthOnly { reason: String, error: String },
    Ready { capabilities: Vec<String> },
    Refused { code: String, message: String },
}

/// One ~60 Hz meter frame, straight from `voiceLevel`. Post-AEC smoothed
/// values from the desktop's own UI — never recomputed here.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelFrame {
    /// Loudness above this Mac's own noise floor: 0 is the floor, 1 is a voice
    /// close to full scale. A quiet room reads 0 rather than a small number, so
    /// the pill never draws its own hiss.
    pub rms: f32,
    /// Spectral shape, one value per band-pass centre in `recorder::BAND_CENTRES`.
    /// Each band is gated on its own noise floor and scaled against the frame's
    /// loudest band, so the row shows a voice's shape and not its room.
    pub bands: [f32; 5],
    pub is_speaking: bool,
    /// Fundamental frequency in Hz, 0 when the frame is unvoiced or too quiet to
    /// measure. Intonation, not loudness: the pill colours with it.
    pub pitch: f32,
}

/// Dictation turns, as the state machine sees them.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "camelCase")]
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
    /// The person stopped speaking: the microphone is closing and the words
    /// are on their way to be transcribed. The pill goes to its working state
    /// at once instead of holding a flat waveform until the answer arrives.
    Finishing,
    /// What the background transcription is doing: `working` (segments are
    /// being answered), `preparing` (the speech model is getting ready),
    /// `waiting` (the desktop asked for a pause) or `fellBack`.
    Status {
        state: String,
        pending: usize,
        seconds: u64,
    },
    /// A second tap continued the take that `Finishing` announced.
    Resumed,
    Ready {
        raw: String,
        polished: String,
        app: String,
        /// True when the Brain was unreachable and the deterministic
        /// dictionary cleanup inserted instead. The pill must say so.
        fallback: bool,
        /// True when the turn's words came from the chunk log rather than a
        /// single finished-file transcription: the batch answer timed out on a
        /// long take and the chunks captured while the mic was open were
        /// stitched instead. The pill must say so.
        chunked: bool,
        /// A long take (hands-free, or at least eight seconds): its words are
        /// shown on a card with a Copy button once they are in.
        long: bool,
        /// How long the person spoke, in seconds: from the key going down to
        /// the stop, before any transcribing or polishing.
        seconds: f32,
        /// Words the model corrected in this one, from its own count.
        fixes: u32,
    },
    Pasted {
        text: String,
        /// Show the words on the result card as well as pasting them.
        card: bool,
    },
    /// Nothing editable had focus, so the words were copied and not pasted.
    /// The card shows them with a Copy button.
    NoTextbox {
        text: String,
    },
    /// The key was tapped, not held, and no second tap followed.
    TooShort,
    /// Which microphone this turn opened.
    Microphone {
        name: String,
    },
    /// A cancelled long take came back through Undo.
    Restored,
    /// A clipboard-history row copied again from the History panel.
    /// Copy-only: the panel holds the focus, so no keystroke is sent.
    Copied {
        text: String,
    },
    Cancelled {
        /// A long take was cancelled: Undo can bring it back for a few seconds.
        undoable: bool,
    },
    Failed {
        message: String,
    },
}

/// Verbs from the menu bar / tray and the global hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "verb", rename_all = "camelCase")]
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
    /// Settings saved a chord: the pill's label reads the registered chords
    /// again instead of keeping the launch-time name.
    HotkeysChanged,
    Quit,
}

pub type EventSink = Arc<dyn Fn(UiEvent) + Send + Sync + 'static>;

/// The core's own executor; the webview owns the main thread, so the voice
/// socket gets a dedicated worker pool and can never stall a frame.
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
