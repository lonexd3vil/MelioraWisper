//! Snippets: speak the shortcut, paste the text.
//!
//! `snippets.json` in the app-data dir (`0600`): `[{trigger, body}]`. When a
//! dictation starts with a trigger, the body replaces it before insertion —
//! the Wispr-Flow-shaped answer to addresses, links and boilerplate. A
//! snippet is plain text, never a command: the body is pasted, not run.

use serde::{Deserialize, Serialize};

use crate::core::restrict_file;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snippet {
    pub trigger: String,
    pub body: String,
}

pub struct Snippets {
    pub rows: Vec<Snippet>,
    path: std::path::PathBuf,
}

impl Snippets {
    pub fn load(store: &std::path::Path) -> Self {
        let path = store.join("snippets.json");
        let rows = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<Snippet>>(&raw).ok())
            .unwrap_or_default();
        if std::fs::read_to_string(&path).is_err() {
            // First run: write the file so the user can discover the shape.
            let _ = std::fs::write(&path, "[]");
            restrict_file(&path);
        }
        Self { rows, path }
    }

    /// Adds a snippet; saying the same trigger again replaces its text.
    pub fn add(&mut self, trigger: &str, body: &str) -> Result<(), String> {
        let (trigger, body) = (trigger.trim(), body.trim());
        if trigger.is_empty() || body.is_empty() {
            return Err("A snippet needs a word to say and the text to paste.".into());
        }
        match self
            .rows
            .iter_mut()
            .find(|row| row.trigger.eq_ignore_ascii_case(trigger))
        {
            Some(row) => row.body = body.to_string(),
            None => self.rows.push(Snippet {
                trigger: trigger.to_string(),
                body: body.to_string(),
            }),
        }
        self.save();
        Ok(())
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.rows.len() {
            self.rows.remove(index);
            self.save();
        }
    }

    fn save(&self) {
        if let Ok(raw) = serde_json::to_string_pretty(&self.rows) {
            let _ = std::fs::write(&self.path, raw);
            restrict_file(&self.path);
        }
    }

    /// Pairs for `polish::expand_snippet`, in file order.
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.rows
            .iter()
            .filter(|row| !row.trigger.trim().is_empty() && !row.body.trim().is_empty())
            .map(|row| (row.trigger.clone(), row.body.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::polish::expand_snippet;

    #[test]
    fn an_empty_store_loads_no_snippets() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Snippets::load(dir.path()).pairs().is_empty());
    }

    #[test]
    fn adding_replaces_the_same_trigger_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let mut snippets = Snippets::load(dir.path());
        snippets.add("addr", "1 Loop").unwrap();
        snippets.add("ADDR", "2 Loop").unwrap();
        assert!(snippets.add("", "x").is_err());
        let again = Snippets::load(dir.path());
        assert_eq!(again.pairs(), [("addr".to_string(), "2 Loop".to_string())]);
        let mut again = again;
        again.remove(0);
        assert!(Snippets::load(dir.path()).pairs().is_empty());
    }

    #[test]
    fn a_trigger_expands_before_insertion() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("snippets.json"),
            r#"[{"trigger": "addr", "body": "1 Infinite Loop"}]"#,
        )
        .unwrap();
        let snippets = Snippets::load(dir.path()).pairs();
        let (text, fired) = expand_snippet("addr", &snippets);
        assert!(fired);
        assert_eq!(text, "1 Infinite Loop");
    }
}
