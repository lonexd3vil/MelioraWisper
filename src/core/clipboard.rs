//! Clipboard history: what the clipboard held, newest first.
//!
//! Dictating displaces whatever the user had copied — and the dictation
//! itself stays on the clipboard afterwards, so it can be pasted again
//! anywhere. Both land here: the displaced text first, then the dictation,
//! so row 0 is always what is on the clipboard right now. The History panel
//! lists the newest five with number keys (`1`–`5`) to paste one again.
//!
//! Plain text only, capped at 20 rows, `0600` like everything else in the
//! store. A privacy surface that cannot be inspected and cleared is a claim,
//! not a feature — the tray's Clear History empties this too.

use serde::{Deserialize, Serialize};

use crate::core::restrict_file;

const MAX_CLIP_ROWS: usize = 20;
const PREVIEW_CHARS: usize = 80;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClipFile {
    rows: Vec<String>,
}

pub struct ClipboardHistory {
    path: std::path::PathBuf,
    rows: Vec<String>,
}

impl ClipboardHistory {
    pub fn new(store: &std::path::Path) -> Self {
        let path = store.join("clipboard-history.json");
        let rows = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<ClipFile>(&raw).ok())
            .map(|file| file.rows)
            .unwrap_or_default();
        Self { path, rows }
    }

    pub fn rows(&self) -> &[String] {
        &self.rows
    }

    /// Record one paste: the displaced text, then the dictation, so the
    /// newest clipboard content is always row 0.
    pub fn record(store: &std::path::Path, displaced: Option<String>, pasted: &str) {
        let mut history = Self::new(store);
        if let Some(previous) = displaced {
            history.push(previous);
        }
        history.push(pasted.to_string());
    }

    pub fn push(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.rows.retain(|row| row != &text);
        self.rows.insert(0, text);
        self.rows.truncate(MAX_CLIP_ROWS);
        self.save();
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.save();
    }

    fn save(&self) {
        if let Ok(raw) = serde_json::to_string_pretty(&ClipFile {
            rows: self.rows.clone(),
        }) {
            let _ = std::fs::write(&self.path, raw);
            restrict_file(&self.path);
        }
    }
}

/// One line for the panel: 80 chars, then an ellipsis. Newlines become
/// spaces so a row can never break the list layout.
pub fn preview(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= PREVIEW_CHARS {
        flat
    } else {
        flat.chars().take(PREVIEW_CHARS - 1).collect::<String>() + "…"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_store_loads_no_rows() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ClipboardHistory::new(dir.path()).rows().is_empty());
    }

    #[test]
    fn record_puts_the_paste_first_and_the_displaced_text_second() {
        let dir = tempfile::tempdir().unwrap();
        ClipboardHistory::record(dir.path(), Some("old copy".to_string()), "dictated");
        let rows = ClipboardHistory::new(dir.path());
        assert_eq!(
            rows.rows(),
            &["dictated".to_string(), "old copy".to_string()]
        );
    }

    #[test]
    fn re_pasting_moves_the_row_back_to_the_top() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = ClipboardHistory::new(dir.path());
        history.push("a".to_string());
        history.push("b".to_string());
        history.push("a".to_string());
        assert_eq!(history.rows(), &["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn history_caps_at_twenty_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = ClipboardHistory::new(dir.path());
        for i in 0..30 {
            history.push(format!("row {i}"));
        }
        assert_eq!(history.rows().len(), 20);
        assert_eq!(history.rows()[0], "row 29");
    }

    #[test]
    fn preview_collapses_whitespace_and_truncates() {
        assert_eq!(preview("hello   world\nnew line"), "hello world new line");
        let long = "x".repeat(200);
        assert!(preview(&long).chars().count() <= PREVIEW_CHARS);
        assert!(preview(&long).ends_with('…'));
    }
}
