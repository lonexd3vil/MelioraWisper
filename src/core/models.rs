//! The installed STT models Wisper can choose from, and the one it stores.
//!
//! The list itself lives in Meliora Desktop. This module only keeps the chosen
//! id beside the hotkey in `settings.json`, preserving anything else that file
//! already holds.

use std::path::Path;

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq)]
pub struct SttModel {
    pub id: String,
    pub label: String,
    /// Whether the desktop can run this engine right now. A row that is not
    /// available (still downloading, or absent) cannot answer a live pass
    /// either, so it is the honest gate for asking for partials.
    pub available: bool,
    /// The desktop's own lifecycle for this engine: `idle`, `preparing`,
    /// `ready` or `failed`. Shown as it is — the selector never guesses.
    pub state: String,
    /// 0..1 while the desktop can report a fraction, negative when it cannot:
    /// compiling a CoreML package has no percentage, and showing the last
    /// download frame through it would be a full bar that does nothing.
    pub progress: f64,
    /// The engine's own sentence for what it is doing or why it failed.
    pub detail: String,
}

impl SttModel {
    /// One line for the selector row. The state is never invented: `idle`
    /// reads "not loaded yet", and a failure carries the desktop's reason.
    pub fn sentence(&self) -> String {
        state_sentence(&self.state, self.progress, &self.detail)
    }
}

/// One lifecycle answer from `GET /v1/extensions/models/state`.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelState {
    pub state: String,
    pub progress: f64,
    pub detail: String,
    pub loaded: bool,
}

impl ModelState {
    pub fn from_value(value: &Value) -> Self {
        Self {
            state: value
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("idle")
                .to_string(),
            progress: value
                .get("progress")
                .and_then(Value::as_f64)
                .unwrap_or(-1.0),
            detail: value
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string(),
            loaded: value
                .get("loaded")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }

    /// Whether polling can stop: nothing else will change without a request.
    pub fn settled(&self) -> bool {
        matches!(self.state.as_str(), "ready" | "failed" | "idle")
    }

    pub fn sentence(&self) -> String {
        state_sentence(&self.state, self.progress, &self.detail)
    }
}

/// A sentence for one of the desktop's lifecycle states.
///
/// The picker draws the richer [`state_sentence`]; this short form is the
/// vocabulary both of them share, and the test pins it.
#[cfg(test)]
pub fn state_label(state: &str) -> &'static str {
    match state {
        "preparing" => "preparing — the first use loads its weights",
        "ready" => "ready",
        "failed" => "failed to load",
        _ => "not loaded yet",
    }
}

/// The full sentence, with the engine's own detail and fraction when it gave
/// them. Kept short enough for a picker row; the long explanation lives in the
/// notice the row writes when the state settles.
pub fn state_sentence(state: &str, progress: f64, detail: &str) -> String {
    match state {
        "preparing" => {
            let what = if detail.is_empty() {
                "preparing — the first use loads its weights".to_string()
            } else {
                format!("preparing — {detail}")
            };
            if progress >= 0.0 {
                format!("{} ({}%)", what, (progress * 100.0).round() as i64)
            } else {
                what
            }
        }
        "ready" => "ready".to_string(),
        "failed" => {
            if detail.is_empty() {
                "failed to load".to_string()
            } else {
                format!("failed — {detail}")
            }
        }
        _ => "not loaded yet".to_string(),
    }
}

/// The engine this app's requests name, or empty for "use Meliora's selected
/// engine".
///
/// It is whatever the desktop says this extension is configured with, held in
/// memory (see [`crate::core::extconfig`]). The file beside the hotkey is no
/// longer asked: it kept a `sttModel` nothing in this app could change, and it
/// overrode the engine chosen in Meliora.
pub fn read_stt_model(_store: &Path) -> String {
    crate::core::extconfig::transcription_engine()
}

/// The engine id an older build stored in `settings.json`. Kept only to read
/// it back for a test of the migration; nothing consults it.
#[cfg(test)]
pub fn read_legacy_stt_model(store: &Path) -> String {
    let raw = std::fs::read_to_string(settings_path(store)).ok();
    let Some(raw) = raw else {
        return String::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return String::new();
    };
    value
        .get("sttModel")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

/// Writes an engine id into the file beside the hotkey. An empty id removes
/// it; startup does that once to clear what an older build left behind.
pub fn write_stt_model(store: &Path, id: &str) -> Result<(), String> {
    let path = settings_path(store);
    let mut value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or_else(|| Value::Object(Map::new()));
    let object = value
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
    let id = id.trim();
    if id.is_empty() {
        object.remove("sttModel");
    } else {
        object.insert("sttModel".into(), Value::String(id.into()));
    }
    std::fs::create_dir_all(store)
        .map_err(|error| format!("could not create {}: {error}", store.display()))?;
    let encoded = serde_json::to_vec_pretty(&value)
        .map_err(|error| format!("could not encode settings: {error}"))?;
    std::fs::write(&path, encoded)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Whether the person asked Wisper to format (clean and shape) the dictated
/// text before it is inserted. Default on — an absent key keeps the shipped
/// behaviour, so a settings file written by an older build is not silently
/// reformatted one way or the other.
pub fn read_format_transcripts(store: &Path) -> bool {
    let raw = std::fs::read_to_string(settings_path(store)).ok();
    let Some(raw) = raw else {
        return true;
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return true;
    };
    value
        .get("formatTranscript")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Write the formatting toggle, preserving every other key in `settings.json`.
pub fn write_format_transcripts(store: &Path, on: bool) -> Result<(), String> {
    let path = settings_path(store);
    let mut value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or_else(|| Value::Object(Map::new()));
    let object = value
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
    if on {
        object.insert("formatTranscript".into(), Value::Bool(true));
    } else {
        object.insert("formatTranscript".into(), Value::Bool(false));
    }
    std::fs::create_dir_all(store)
        .map_err(|error| format!("could not create {}: {error}", store.display()))?;
    let encoded = serde_json::to_vec_pretty(&value)
        .map_err(|error| format!("could not encode settings: {error}"))?;
    std::fs::write(&path, encoded)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Whether Processed Dictations is on: the whole dictation goes through the
/// assistant in the chosen style. Default off.
pub fn read_processed(store: &Path) -> bool {
    read_key(store, "processedDictation")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

pub fn write_processed(store: &Path, on: bool) -> Result<(), String> {
    write_key(store, "processedDictation", Value::Bool(on))
}

/// The chosen dictation style id; formal until the person picks another.
pub fn read_style(store: &Path) -> String {
    read_key(store, "dictationStyle")
        .and_then(|value| value.as_str().map(str::to_string))
        .filter(|id| crate::core::polish::DictationStyle::parse(id).is_some())
        .unwrap_or_else(|| "formal".to_string())
}

pub fn write_style(store: &Path, id: &str) -> Result<(), String> {
    if crate::core::polish::DictationStyle::parse(id).is_none() {
        return Err(format!("no dictation style \"{id}\""));
    }
    write_key(store, "dictationStyle", Value::String(id.to_string()))
}

/// The person's own typing speed, which the speaking speed is set against.
pub fn read_typing_wpm(store: &Path) -> u32 {
    read_key(store, "typingWpm")
        .and_then(|value| value.as_u64())
        .map(|wpm| wpm as u32)
        .filter(|wpm| (5..=300).contains(wpm))
        .unwrap_or(crate::core::insights::DEFAULT_TYPING_WPM)
}

pub fn write_typing_wpm(store: &Path, wpm: u32) -> Result<(), String> {
    if !(5..=300).contains(&wpm) {
        return Err("Typing speed is between 5 and 300 words a minute.".into());
    }
    write_key(store, "typingWpm", Value::from(wpm))
}

/// The voice chosen for one kind of app. Falls back to the single style an
/// earlier build kept, then to formal; a style the category does not offer
/// is casual, as everywhere.
pub fn read_category_style(
    store: &Path,
    category: crate::core::polish::AppCategory,
) -> crate::core::polish::DictationStyle {
    use crate::core::polish::DictationStyle;
    let chosen = read_key(store, "categoryStyles")
        .and_then(|map| map.get(category.id()).and_then(|id| id.as_str().map(str::to_string)))
        .and_then(|id| DictationStyle::parse(&id))
        .or_else(|| DictationStyle::parse(&read_style(store)))
        .unwrap_or(DictationStyle::Formal);
    chosen.for_category(category)
}

pub fn write_category_style(
    store: &Path,
    category: crate::core::polish::AppCategory,
    style: &str,
) -> Result<(), String> {
    let parsed = crate::core::polish::DictationStyle::parse(style)
        .ok_or_else(|| format!("no dictation style \"{style}\""))?;
    if !parsed.available_in(category) {
        return Err(format!("{} is not offered for {}.", parsed.label(), category.label()));
    }
    let mut map = read_key(store, "categoryStyles")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    map.insert(category.id().to_string(), Value::String(style.to_string()));
    write_key(store, "categoryStyles", Value::Object(map))
}

fn read_key(store: &Path, key: &str) -> Option<Value> {
    let raw = std::fs::read_to_string(settings_path(store)).ok()?;
    serde_json::from_str::<Value>(&raw).ok()?.get(key).cloned()
}

fn write_key(store: &Path, key: &str, new: Value) -> Result<(), String> {
    let path = settings_path(store);
    let mut value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or_else(|| Value::Object(Map::new()));
    value
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?
        .insert(key.into(), new);
    std::fs::create_dir_all(store)
        .map_err(|error| format!("could not create {}: {error}", store.display()))?;
    let encoded = serde_json::to_vec_pretty(&value)
        .map_err(|error| format!("could not encode settings: {error}"))?;
    std::fs::write(&path, encoded)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn settings_path(store: &Path) -> std::path::PathBuf {
    store.join("settings.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "meliora-wisper-model-{name}-{}",
            std::process::id()
        ))
    }

    #[test]
    fn a_state_reads_as_a_sentence() {
        assert_eq!(state_label("ready"), "ready");
        assert!(state_label("preparing").starts_with("preparing"));
        assert_eq!(state_label("failed"), "failed to load");
        assert_eq!(state_label("idle"), "not loaded yet");
    }

    #[test]
    fn a_prepare_with_progress_says_how_far() {
        assert_eq!(
            state_sentence("preparing", 0.42, "downloading the weights"),
            "preparing — downloading the weights (42%)"
        );
        assert_eq!(
            state_sentence("preparing", -1.0, ""),
            "preparing — the first use loads its weights"
        );
    }

    #[test]
    fn a_failure_keeps_the_desktop_sentence() {
        assert_eq!(
            state_sentence("failed", 0.0, "the weights are not whole on disk"),
            "failed — the weights are not whole on disk"
        );
        assert_eq!(state_sentence("failed", 0.0, ""), "failed to load");
    }

    #[test]
    fn a_state_answer_is_read_without_guessing() {
        let value: Value = serde_json::from_str(
            r#"{"state":"preparing","progress":0.5,"loaded":false,"detail":"compiling"}"#,
        )
        .unwrap();
        let state = ModelState::from_value(&value);
        assert_eq!(state.state, "preparing");
        assert_eq!(state.progress, 0.5);
        assert_eq!(state.detail, "compiling");
        assert!(!state.loaded);
        assert!(!state.settled());

        let missing: Value = serde_json::from_str("{}").unwrap();
        let idle = ModelState::from_value(&missing);
        assert_eq!(idle.state, "idle");
        assert_eq!(idle.progress, -1.0);
        assert!(idle.settled());
    }

    #[test]
    fn a_model_choice_survives_the_hotkey_writer() {
        let dir = temp_dir("roundtrip");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"hotkey":"ctrl+space","other":true}"#,
        )
        .unwrap();
        write_stt_model(&dir, "parakeet-ultra").unwrap();
        assert_eq!(read_legacy_stt_model(&dir), "parakeet-ultra");
        // The file is no longer the engine: the desktop's choice is.
        assert_eq!(read_stt_model(&dir), "");
        let raw = std::fs::read_to_string(dir.join("settings.json")).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["hotkey"], "ctrl+space");
        assert_eq!(value["other"], true);
        write_stt_model(&dir, "").unwrap();
        assert_eq!(read_legacy_stt_model(&dir), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_format_toggle_round_trips_and_defaults_on() {
        let dir = temp_dir("format");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), "{}").unwrap();
        assert!(read_format_transcripts(&dir));
        write_format_transcripts(&dir, false).unwrap();
        assert!(!read_format_transcripts(&dir));
        write_format_transcripts(&dir, true).unwrap();
        assert!(read_format_transcripts(&dir));
        // An older settings file with no key at all keeps formatting on.
        std::fs::write(dir.join("settings.json"), r#"{"hotkey":"ctrl+space"}"#).unwrap();
        assert!(read_format_transcripts(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
