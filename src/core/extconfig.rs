//! The configuration Meliora Desktop holds for this extension.
//!
//! Desktop owns it (Settings → Extensions → MelioraWisper). This app reads it
//! when it connects and again whenever the desktop pushes a `settings` frame,
//! and the engine and model it uses come from here — never from a copy of its
//! own. A copy of its own is how a speech engine chosen in Meliora (Whisper)
//! was ignored: the file beside the hotkey still named Phonon, and that file
//! won every request.
//!
//! Changes made in this app's own window go back through
//! `PUT /v1/extension/settings`, so the desktop's pane shows them at once.

use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use serde_json::Value;

/// What the desktop says this app is configured with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtConfig {
    /// Whether the desktop has told this run its settings yet.
    pub synced: bool,
    /// The kinds of thing this app is configured with (`chat`, `transcription`
    /// and `voice`), as the desktop derived them from what it uses.
    pub uses: Vec<String>,
    /// The chat model for the polish pass, or empty for Meliora's own choice.
    pub model: String,
    /// The speech engine, or empty for the transcriber selected in Meliora.
    pub transcription_engine: String,
    /// What an empty engine resolves to today, for the window to say.
    pub default_engine: String,
    /// The signed-in reader's first name, for a greeting; empty when signed out.
    pub first_name: String,
}

fn slot() -> &'static Mutex<ExtConfig> {
    static CURRENT: OnceLock<Mutex<ExtConfig>> = OnceLock::new();
    CURRENT.get_or_init(|| Mutex::new(ExtConfig::default()))
}

/// The configuration as last synced.
pub fn current() -> ExtConfig {
    slot()
        .lock()
        .map(|config| config.clone())
        .unwrap_or_default()
}

/// The engine a transcription request should name: the desktop's choice for
/// this app, or empty so the desktop applies its own. Empty until the first
/// sync, so a stale value can never be sent in its place.
pub fn transcription_engine() -> String {
    let config = current();
    if config.synced {
        config.transcription_engine
    } else {
        String::new()
    }
}

/// Reads a `settings` object (a `helloResult` field, a `settings` frame, or the
/// `settings` of a `PUT` answer). Returns whether anything changed.
pub fn apply(settings: &Value) -> bool {
    let text = |key: &str| {
        settings
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let uses = settings
        .get("uses")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let next = ExtConfig {
        synced: true,
        uses,
        model: text("model"),
        transcription_engine: text("transcriptionEngine"),
        default_engine: settings
            .get("defaults")
            .and_then(|defaults| defaults.get("transcriptionEngine"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        first_name: text("firstName"),
    };
    let Ok(mut config) = slot().lock() else {
        return false;
    };
    if *config == next {
        return false;
    }
    *config = next;
    true
}

#[cfg(test)]
pub fn reset_for_test() {
    if let Ok(mut config) = slot().lock() {
        *config = ExtConfig::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // One lock for the tests below: they share the process-wide slot.
    static GUARD: Mutex<()> = Mutex::new(());

    #[test]
    fn no_engine_is_sent_before_the_desktop_has_spoken() {
        let _guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        assert_eq!(transcription_engine(), "");
    }

    #[test]
    fn the_desktops_engine_is_the_one_used_and_a_change_is_reported() {
        let _guard = GUARD.lock().unwrap_or_else(|e| e.into_inner());
        reset_for_test();
        let settings = json!({
            "uses": ["chat", "transcription"],
            "model": "provider:Groq/openai/gpt-oss-20b",
            "transcriptionEngine": "whisper.cpp",
            "defaults": { "transcriptionEngine": "phonon-2" }
        });
        assert!(apply(&settings));
        assert_eq!(transcription_engine(), "whisper.cpp");
        assert_eq!(current().model, "provider:Groq/openai/gpt-oss-20b");
        assert!(!apply(&settings), "the same settings are not a change");
        assert!(apply(
            &json!({ "uses": ["transcription"], "transcriptionEngine": "" })
        ));
        assert_eq!(transcription_engine(), "");
    }
}
