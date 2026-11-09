//! The summon chord: a setting, not a constant.
//!
//! The app writes `settings.json` into its config dir and reads it on launch.
//! A bare key is rejected on purpose — a dictation hotkey that fires while
//! typing is a bug. `MELIORA_WISPR_HOTKEY` overrides one run.

use serde::{Deserialize, Serialize};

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
            parts.push("Cmd");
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

/// Resolve the active spec: env override, then settings file, then default.
pub fn resolve_spec(store: &std::path::Path) -> String {
    if let Ok(env) = std::env::var("MELIORA_WISPR_HOTKEY") {
        if !env.trim().is_empty() {
            return env.trim().to_string();
        }
    }
    let path = store.join("settings.json");
    if let Ok(raw) = std::fs::read_to_string(&path) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(hotkey) = value.get("hotkey").and_then(|v| v.as_str()) {
                if !hotkey.trim().is_empty() {
                    return hotkey.trim().to_string();
                }
            }
        }
    }
    "ctrl+space".to_string()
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
}
