//! The summon chords: settings, not constants.
//!
//! The app writes `settings.json` into its config dir and reads it on launch.
//! A bare key is rejected on purpose — a dictation hotkey that fires while
//! typing is a bug. `MELIORA_WISPR_HOTKEY` overrides the primary chord for one
//! run (and wins over anything Settings saved, so a test run cannot be locked
//! out by a chord the OS refuses).
//!
//! Two chords exist because a laptop and a full keyboard do not share a
//! comfortable one: `hotkey` is the primary and `hotkey2` the optional second.
//! Either summons the pill; neither is a fallback the app picks on its own.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The settings key for the primary chord.
pub const PRIMARY_KEY: &str = "hotkey";
/// The settings key for the optional second chord.
pub const SECONDARY_KEY: &str = "hotkey2";
/// What the app summons with when nobody has chosen.
pub const DEFAULT_SPEC: &str = "ctrl+space";

/// What Settings and the pill show for one chord: the spec on disk, the label
/// to draw, and whether the OS accepted it. `registered: false` is a fact to
/// show, never a state to hide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyState {
    pub spec: String,
    pub label: String,
    pub detail: String,
    pub registered: bool,
}

impl HotkeyState {
    pub fn unset() -> Self {
        Self {
            spec: String::new(),
            label: String::new(),
            detail: String::new(),
            registered: false,
        }
    }

    pub fn is_set(&self) -> bool {
        !self.spec.trim().is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedHotkey {
    pub ctrl: bool,
    pub cmd: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: String,
}

impl ParsedHotkey {
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.cmd {
            // The same modifier has a different name per platform: calling the
            // Windows key "Cmd" would be a label nobody can match to their
            // keyboard.
            parts.push(if cfg!(target_os = "windows") {
                "Win"
            } else {
                "Cmd"
            });
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(&self.key);
        parts.join("+")
    }

    #[cfg(target_os = "macos")]
    pub fn shortcut(&self) -> global_hotkey::hotkey::HotKey {
        use global_hotkey::hotkey::{HotKey, Modifiers};
        let mut mods = Modifiers::empty();
        if self.ctrl {
            mods |= Modifiers::CONTROL;
        }
        if self.cmd {
            mods |= Modifiers::META;
        }
        if self.alt {
            mods |= Modifiers::ALT;
        }
        if self.shift {
            mods |= Modifiers::SHIFT;
        }
        HotKey::new(Some(mods), key_code(&self.key))
    }

    #[cfg(not(target_os = "macos"))]
    pub fn shortcut(&self) -> global_hotkey::hotkey::HotKey {
        use global_hotkey::hotkey::{HotKey, Modifiers};
        let mut mods = Modifiers::empty();
        if self.ctrl {
            mods |= Modifiers::CONTROL;
        }
        if self.cmd {
            mods |= Modifiers::META;
        }
        if self.alt {
            mods |= Modifiers::ALT;
        }
        if self.shift {
            mods |= Modifiers::SHIFT;
        }
        HotKey::new(Some(mods), key_code(&self.key))
    }
}

#[cfg(any(target_os = "macos", not(target_os = "macos")))]
fn key_code(key: &str) -> global_hotkey::hotkey::Code {
    use global_hotkey::hotkey::Code;
    let lower = key.to_lowercase();
    match lower.as_str() {
        "space" => Code::Space,
        "fn" => Code::Fn,
        "enter" => Code::Enter,
        "escape" | "esc" => Code::Escape,
        "tab" => Code::Tab,
        "up" => Code::ArrowUp,
        "down" => Code::ArrowDown,
        "left" => Code::ArrowLeft,
        "right" => Code::ArrowRight,
        s if s.len() == 1 => {
            let c = s.chars().next().unwrap_or(' ');
            match c {
                'a' => Code::KeyA,
                'b' => Code::KeyB,
                'c' => Code::KeyC,
                'd' => Code::KeyD,
                'e' => Code::KeyE,
                'f' => Code::KeyF,
                'g' => Code::KeyG,
                'h' => Code::KeyH,
                'i' => Code::KeyI,
                'j' => Code::KeyJ,
                'k' => Code::KeyK,
                'l' => Code::KeyL,
                'm' => Code::KeyM,
                'n' => Code::KeyN,
                'o' => Code::KeyO,
                'p' => Code::KeyP,
                'q' => Code::KeyQ,
                'r' => Code::KeyR,
                's' => Code::KeyS,
                't' => Code::KeyT,
                'u' => Code::KeyU,
                'v' => Code::KeyV,
                'w' => Code::KeyW,
                'x' => Code::KeyX,
                'y' => Code::KeyY,
                'z' => Code::KeyZ,
                '0' => Code::Digit0,
                '1' => Code::Digit1,
                '2' => Code::Digit2,
                '3' => Code::Digit3,
                '4' => Code::Digit4,
                '5' => Code::Digit5,
                '6' => Code::Digit6,
                '7' => Code::Digit7,
                '8' => Code::Digit8,
                '9' => Code::Digit9,
                _ => Code::Space,
            }
        }
        _ => Code::Space,
    }
}

/// Parse `ctrl+space`-style chords. At least one modifier plus a key.
pub fn parse(spec: &str) -> Result<ParsedHotkey, String> {
    let mut ctrl = false;
    let mut cmd = false;
    let mut alt = false;
    let mut shift = false;
    let mut key: Option<String> = None;
    for part in spec.split('+') {
        match part.trim().to_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "cmd" | "meta" | "super" | "win" | "command" => cmd = true,
            "alt" | "option" => alt = true,
            "shift" => shift = true,
            "" => {}
            other => {
                if key.is_some() {
                    return Err(format!(
                        "'{spec}' names two keys; use one key plus modifiers."
                    ));
                }
                key = Some(other.to_string());
            }
        }
    }
    let key = key.ok_or_else(|| {
        format!("'{spec}' needs a key as well as modifiers (for example ctrl+space).")
    })?;
    if !(ctrl || cmd || alt || shift) {
        return Err(format!(
            "'{spec}' needs at least one modifier; a bare key would fire while typing."
        ));
    }
    Ok(ParsedHotkey {
        ctrl,
        cmd,
        alt,
        shift,
        key: display_key(&key),
    })
}

fn display_key(key: &str) -> String {
    match key {
        "space" => "Space".to_string(),
        "fn" => "Fn".to_string(),
        s if s.len() == 1 => s.to_uppercase(),
        other => {
            let mut out = other.to_string();
            if let Some(first) = out.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            out
        }
    }
}

pub fn display_label(spec: &str) -> String {
    parse(spec)
        .map(|parsed| parsed.label())
        .unwrap_or_else(|_| spec.to_string())
}

/// Both specs, primary first: env override, then settings file, then default
/// for the primary; the secondary is empty when nobody has added one.
pub fn resolve_specs(store: &Path) -> Vec<String> {
    let primary = std::env::var("MELIORA_WISPR_HOTKEY")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| read_spec(store, 0))
        .unwrap_or_else(|| DEFAULT_SPEC.to_string());
    let secondary = read_spec(store, 1).unwrap_or_default();
    vec![primary, secondary]
}

/// The stored chord for one slot, or `None` when the file has no usable value.
pub fn read_spec(store: &Path, index: usize) -> Option<String> {
    let raw = std::fs::read_to_string(settings_path(store)).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let key = slot_key(index);
    value
        .get(key)
        .and_then(Value::as_str)
        .map(|spec| spec.trim().to_string())
        .filter(|spec| !spec.is_empty())
}

/// Write one slot, preserving every other key in `settings.json`. An empty
/// spec removes the slot: the primary then falls back to the default, and the
/// secondary is simply gone.
pub fn write_spec(store: &Path, index: usize, spec: &str) -> Result<(), String> {
    let path = settings_path(store);
    let mut value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or_else(|| Value::Object(Map::new()));
    let object = value
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", path.display()))?;
    let key = slot_key(index);
    let spec = spec.trim();
    if spec.is_empty() {
        object.remove(key);
    } else {
        object.insert(key.to_string(), Value::String(spec.to_string()));
    }
    std::fs::create_dir_all(store)
        .map_err(|error| format!("could not create {}: {error}", store.display()))?;
    let encoded = serde_json::to_vec_pretty(&value)
        .map_err(|error| format!("could not encode settings: {error}"))?;
    std::fs::write(&path, encoded)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn slot_key(index: usize) -> &'static str {
    if index == 0 {
        PRIMARY_KEY
    } else {
        SECONDARY_KEY
    }
}

fn settings_path(store: &Path) -> PathBuf {
    store.join("settings.json")
}

/// A spec built from a captured keystroke. `None` when the captured key is not
/// one the OS hotkey table can name or no modifier was held — better a sentence
/// in Settings than a chord that silently became Space.
pub fn spec_for(key: &str, ctrl: bool, cmd: bool, alt: bool, shift: bool) -> Option<String> {
    let key = key.trim().to_lowercase();
    if !is_key_name(&key) || !(ctrl || cmd || alt || shift) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    if ctrl {
        parts.push("ctrl");
    }
    if cmd {
        parts.push("cmd");
    }
    if alt {
        parts.push("alt");
    }
    if shift {
        parts.push("shift");
    }
    parts.push(&key);
    Some(parts.join("+"))
}

fn is_key_name(key: &str) -> bool {
    matches!(
        key,
        "space" | "fn" | "enter" | "escape" | "esc" | "tab" | "up" | "down" | "left" | "right"
    ) || (key.len() == 1
        && key
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chord_with_a_modifier_and_a_key_parses() {
        let parsed = parse("ctrl+space").unwrap();
        assert!(parsed.ctrl);
        assert_eq!(parsed.key, "Space");
        assert_eq!(parsed.label(), "Ctrl+Space");
    }

    #[test]
    fn a_bare_key_is_rejected() {
        assert!(parse("space").is_err());
    }

    #[test]
    fn two_keys_are_rejected() {
        assert!(parse("ctrl+a+b").is_err());
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "meliora-wisper-hotkey-{name}-{}",
            std::process::id()
        ))
    }

    #[test]
    fn a_second_chord_survives_the_model_writer() {
        let dir = temp_dir("second");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("settings.json"),
            r#"{"hotkey":"ctrl+space","sttModel":"parakeet"}"#,
        )
        .unwrap();
        write_spec(&dir, 1, "cmd+shift+d").unwrap();
        let specs = resolve_specs(&dir);
        assert_eq!(specs[0], "ctrl+space");
        assert_eq!(specs[1], "cmd+shift+d");
        let raw: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(raw["sttModel"], "parakeet");
        write_spec(&dir, 1, "").unwrap();
        assert_eq!(resolve_specs(&dir)[1], "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_captured_keystroke_becomes_a_spec_only_when_it_can_be_registered() {
        assert_eq!(
            spec_for("d", true, true, false, false).as_deref(),
            Some("ctrl+cmd+d")
        );
        assert_eq!(
            spec_for("space", false, true, false, false).as_deref(),
            Some("cmd+space")
        );
        // A bare key, a key the table cannot name, and a chord with no key are
        // all refused rather than quietly coerced into something registrable.
        assert_eq!(spec_for("d", false, false, false, false), None);
        assert_eq!(spec_for("backspace", true, false, false, false), None);
        assert!(parse(&spec_for("right", true, false, true, false).unwrap()).is_ok());
    }
}
