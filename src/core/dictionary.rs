//! The personal dictionary: words Flow must spell right.
//!
//! One JSON file (`dictionary.json`) in the app-data dir, `0600`. Entries are
//! `(wrong, right)` pairs plus a plain word list; both are applied in
//! `polish::apply_dictionary` before the Brain sees the text, and the `right`
//! side is sent as the polish hint. Nothing here is a command: a word never
//! becomes an action.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::core::restrict_file;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Dictionary {
    #[serde(default)]
    pub words: Vec<String>,
    #[serde(default)]
    pub corrections: Vec<Correction>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Correction {
    pub from: String,
    pub to: String,
}

/// Words and names that ship with the app, so they are spelled right from the
/// first dictation without anyone adding them: the products and the studio.
/// They are part of the binary, not of anyone's `dictionary.json`, which stays
/// theirs to edit, and a word the person adds that is already here is not
/// listed twice.
pub const BUILTIN_TERMS: &[&str] = &[
    "Meliora",
    "Meliora Desktop",
    "Meliora Cloud",
    "Meliora Spotlight",
    "Meliora Brain",
    "MelioraWispr",
    "Wispr",
    "Oura",
    "Oura Plus",
    "Unravler",
    "Unravler Media",
];

/// Mis-hearings that are not close enough in spelling for the near-miss rule,
/// and plain words they must never be confused with, so only the sure ones.
pub const BUILTIN_CORRECTIONS: &[(&str, &str)] = &[
    ("melura", "Meliora"),
    ("milliora", "Meliora"),
    ("melyora", "Meliora"),
    ("meleora", "Meliora"),
    ("meliara", "Meliora"),
    ("maliora", "Meliora"),
    ("millyora", "Meliora"),
    ("unraveler", "Unravler"),
    ("unraveller", "Unravler"),
    ("unravlr", "Unravler"),
];

impl Dictionary {
    /// The single-word terms the near-miss rule looks for: the shipped ones and
    /// the person's own words.
    pub fn vocabulary(&self) -> Vec<String> {
        let mut out: Vec<String> = BUILTIN_TERMS.iter().map(|t| t.to_string()).collect();
        for word in &self.words {
            if !out.iter().any(|known| known.eq_ignore_ascii_case(word.trim())) {
                out.push(word.trim().to_string());
            }
        }
        out
    }

    pub fn path(store: &std::path::Path) -> PathBuf {
        store.join("dictionary.json")
    }

    pub fn load(store: &std::path::Path) -> Self {
        let path = Self::path(store);
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        if raw.trim().is_empty() {
            // First run: write the file so the user can discover and edit
            // their own dictionary. A privacy surface that cannot be
            // inspected is a claim, not a feature.
            let fresh = Self::default();
            fresh.save(store);
            return fresh;
        }
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, store: &std::path::Path) {
        let path = Self::path(store);
        if let Ok(raw) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(&path, raw);
            restrict_file(&path);
        }
    }

    /// Adds a word to spell right, or a correction when [from] is given. A
    /// duplicate is ignored rather than listed twice.
    pub fn add(&mut self, from: &str, to: &str) -> Result<(), String> {
        let (from, to) = (from.trim(), to.trim());
        if to.is_empty() {
            return Err("Type the word first.".into());
        }
        if from.is_empty() {
            if !self.words.iter().any(|word| word.eq_ignore_ascii_case(to)) {
                self.words.push(to.to_string());
            }
        } else if !self
            .corrections
            .iter()
            .any(|c| c.from.eq_ignore_ascii_case(from))
        {
            self.corrections.push(Correction {
                from: from.to_string(),
                to: to.to_string(),
            });
        }
        Ok(())
    }

    pub fn remove_word(&mut self, index: usize) {
        if index < self.words.len() {
            self.words.remove(index);
        }
    }

    pub fn remove_correction(&mut self, index: usize) {
        if index < self.corrections.len() {
            self.corrections.remove(index);
        }
    }

    /// Every pair the polisher applies: explicit corrections plus each plain
    /// word mapped to itself (so the Brain hint carries the spelling).
    pub fn pairs(&self) -> Vec<(String, String)> {
        // The person's own entries come first, so one of theirs wins over a
        // shipped one for the same word.
        let mut out: Vec<(String, String)> = self
            .corrections
            .iter()
            .filter(|c| !c.from.trim().is_empty() && !c.to.trim().is_empty())
            .map(|c| (c.from.clone(), c.to.clone()))
            .collect();
        for word in &self.words {
            let word = word.trim();
            if !word.is_empty() {
                out.push((word.to_string(), word.to_string()));
            }
        }
        for (from, to) in BUILTIN_CORRECTIONS {
            out.push((from.to_string(), to.to_string()));
        }
        for term in BUILTIN_TERMS {
            out.push((term.to_string(), term.to_string()));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_store_loads_an_empty_dictionary() {
        let dir = tempfile::tempdir().unwrap();
        let dict = Dictionary::load(dir.path());
        assert!(dict.words.is_empty());
        assert!(dict.corrections.is_empty());
    }

    #[test]
    fn a_word_and_a_correction_are_added_once() {
        let mut dict = Dictionary::default();
        dict.add("", "Meliora").unwrap();
        dict.add("", "meliora").unwrap();
        dict.add("btw", "by the way").unwrap();
        dict.add("BTW", "by the way").unwrap();
        assert_eq!(dict.words, ["Meliora"]);
        assert_eq!(dict.corrections.len(), 1);
        assert!(dict.add("x", "  ").is_err());
        dict.remove_word(0);
        dict.remove_correction(0);
        assert!(dict.words.is_empty() && dict.corrections.is_empty());
    }

    #[test]
    fn the_products_are_spelled_right_with_an_empty_dictionary() {
        use crate::core::polish::{apply_dictionary, apply_vocabulary};
        let dict = Dictionary::default();
        let said = "the Melura Desktop and the milliora cloud, unraveler media";
        let fixed = apply_vocabulary(&apply_dictionary(said, &dict.pairs()), &dict.vocabulary());
        assert_eq!(fixed, "the Meliora Desktop and the Meliora cloud, Unravler media");
    }

    #[test]
    fn a_shipped_term_is_not_listed_twice_when_the_person_adds_it() {
        let dict = Dictionary {
            words: vec!["meliora".to_string(), "Zephyr".to_string()],
            corrections: vec![],
        };
        let vocabulary = dict.vocabulary();
        assert_eq!(vocabulary.iter().filter(|t| t.eq_ignore_ascii_case("meliora")).count(), 1);
        assert!(vocabulary.contains(&"Zephyr".to_string()));
    }

    #[test]
    fn pairs_carry_both_lists() {
        let dict = Dictionary {
            words: vec!["Meliora".to_string()],
            corrections: vec![Correction {
                from: "unravler".to_string(),
                to: "Unravler".to_string(),
            }],
        };
        let pairs = dict.pairs();
        assert!(pairs.iter().any(|(_, right)| right == "Meliora"));
        assert!(pairs.iter().any(|(_, right)| right == "Unravler"));
    }
}
