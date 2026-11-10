//! The installed STT models Wisper can choose from, and the one it stores.
//!
//! The list itself lives in Meliora Desktop. This module only keeps the chosen
//! id beside the hotkey in `settings.json`, preserving anything else that file
//! already holds.

use std::path::Path;

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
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
}

/// A sentence for one of the desktop's lifecycle states.
pub fn state_label(state: &str) -> &'static str {
    match state {
        "preparing" => "preparing — the first use loads its weights",
        "ready" => "ready",
        "failed" => "failed to load",
        _ => "not loaded yet",
    }
}

/// The stored engine id, or empty for "use Meliora's selected engine".
pub fn read_stt_model(store: &Path) -> String {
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

/// Writes the chosen engine id. An empty id removes the override and lets the
/// desktop use its own selected engine.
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
        assert_eq!(read_stt_model(&dir), "parakeet-ultra");
        let raw = std::fs::read_to_string(dir.join("settings.json")).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["hotkey"], "ctrl+space");
        assert_eq!(value["other"], true);
        write_stt_model(&dir, "").unwrap();
        assert_eq!(read_stt_model(&dir), "");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
