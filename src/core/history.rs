//! Dictation history: what was pasted, where, and when.
//!
//! A visible list with a clear action — the same privacy posture as Search's
//! index inspector. Plain text plus the frontmost app name; never the token,
//! never audio. `0600`, capped at 200 rows.

use serde::{Deserialize, Serialize};

use crate::core::restrict_file;

const MAX_ROWS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRow {
    pub text: String,
    pub app: String,
    pub at: String,
    /// Words in the raw transcript, before any clean-up or rewrite.
    #[serde(default)]
    pub raw_words: u32,
    /// How long the person spoke, in seconds.
    #[serde(default)]
    pub seconds: f32,
    /// The transcript as heard, before any clean-up. Empty for a row saved
    /// before both copies were kept.
    #[serde(default)]
    pub raw: String,
    /// The Brain could not be reached, so `text` is only the dictionary's fix.
    #[serde(default)]
    pub fallback: bool,
    /// The speech engine that heard it, as Meliora named it.
    #[serde(default)]
    pub engine: String,
}

pub struct History {
    path: std::path::PathBuf,
    pub rows: Vec<HistoryRow>,
}

impl History {
    pub fn new(store: &std::path::Path) -> Self {
        let path = store.join("history.json");
        let rows = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<HistoryRow>>(&raw).ok())
            .unwrap_or_default();
        Self { path, rows }
    }

    pub fn push(&mut self, text: String, app: String) {
        self.push_timed(text, app, 0, 0.0);
    }

    /// A dictation with what it took to say: the raw words and the seconds
    /// spoken, which is where the speaking speed comes from.
    pub fn push_timed(&mut self, text: String, app: String, raw_words: u32, seconds: f32) {
        self.push_full(text, app, String::new(), false, String::new(), raw_words, seconds);
    }

    /// A dictation with both of its versions: what was heard and what went in.
    pub fn push_full(
        &mut self,
        text: String,
        app: String,
        raw: String,
        fallback: bool,
        engine: String,
        raw_words: u32,
        seconds: f32,
    ) {
        let at = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();
        self.rows.insert(
            0,
            HistoryRow {
                text,
                app,
                at,
                raw_words,
                seconds,
                raw,
                fallback,
                engine,
            },
        );
        self.rows.truncate(MAX_ROWS);
        self.save();
    }

    pub fn clear(&mut self) {
        self.rows.clear();
        self.save();
    }

    fn save(&self) {
        if let Ok(raw) = serde_json::to_string_pretty(&self.rows) {
            let _ = std::fs::write(&self.path, raw);
            restrict_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_caps_at_two_hundred_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new(dir.path());
        for i in 0..250 {
            history.push(format!("row {i}"), "Mail".to_string());
        }
        assert_eq!(history.rows.len(), 200);
        assert_eq!(history.rows[0].text, "row 249");
    }
}
