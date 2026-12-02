//! The Settings window: one snapshot, two tabs, no state of its own.
//!
//! The page asks for a snapshot and draws it. Every write goes back through a
//! command that persists through `core` and answers with the new snapshot, so
//! the window can never show a count that is not on disk — a paste that landed
//! while it was open is in the next snapshot, not in a stale copy.
//!
//! Nothing here knows about a window. The snapshot is data; the Tauri window
//! around it is `src/main.rs`.

use std::path::Path;

use serde::Serialize;

use crate::core::clipboard::{preview, ClipboardHistory};
use crate::core::history::History;
use crate::core::hotkey::HotkeyState;

/// Rows the History tab shows. The files keep 200 and 20; the window is a
/// glance, not an archive.
pub const HISTORY_ROWS: usize = 8;
pub const CLIPBOARD_ROWS: usize = 5;

/// One chord, as the window draws it: what is stored, what to label it, and
/// whether the OS accepted it — a refused chord is shown, never hidden.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyRow {
    pub spec: String,
    pub label: String,
    pub detail: String,
    pub registered: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DictationRow {
    pub at: String,
    pub app: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardRow {
    pub index: usize,
    pub text: String,
    pub preview: String,
}

/// Everything the two tabs draw in one answer.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// The desktop's own state sentence, the same one the pill would show.
    pub status: String,
    pub status_bad: bool,
    pub hotkeys: Vec<HotkeyRow>,
    pub history: Vec<DictationRow>,
    pub clipboard: Vec<ClipboardRow>,
    pub version: String,
    /// The dictation key is fn (a Mac), not a chord the person chose.
    pub fn_key: bool,
    /// The system lets this app see the fn key.
    pub fn_trusted: bool,
    /// Processed Dictations: the assistant rewrites every dictation.
    pub processed: bool,
    /// The chosen style id.
    pub style: String,
    pub styles: Vec<StyleRow>,
    /// The microphones, the system's current input marked.
    pub inputs: Vec<crate::inputs::InputRow>,
    /// Speaking speed against typing speed.
    pub insights: crate::core::insights::Insights,
    pub dictionary: crate::core::dictionary::Dictionary,
    pub snippets: Vec<crate::core::snippets::Snippet>,
    pub categories: Vec<CategoryRow>,
    pub cloud: CloudView,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CategoryRow {
    pub id: String,
    pub label: String,
    /// The chosen style id for this kind of app.
    pub style: String,
    /// The styles this kind of app offers.
    pub offered: Vec<String>,
}

/// The cloud providers as the page sees them: never the key itself.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CloudView {
    pub speech: String,
    pub polish: String,
    pub providers: Vec<ProviderRow>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRow {
    pub id: String,
    pub label: String,
    pub has_key: bool,
    pub stt_model: String,
    pub chat_model: String,
    pub default_stt: String,
    pub default_chat: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StyleRow {
    pub id: String,
    pub label: String,
    pub detail: String,
}

/// Build the snapshot from what is on disk right now.
pub fn snapshot(
    store: &Path,
    hotkeys: Vec<HotkeyState>,
    status: (String, bool),
    version: &str,
) -> Snapshot {
    let history = History::new(store);
    let clipboard = ClipboardHistory::new(store);
    Snapshot {
        status: status.0,
        status_bad: status.1,
        hotkeys: hotkeys.into_iter().map(row).collect(),
        history: history
            .rows
            .iter()
            .take(HISTORY_ROWS)
            .map(|entry| DictationRow {
                at: entry.at.clone(),
                app: entry.app.clone(),
                text: entry.text.clone(),
            })
            .collect(),
        clipboard: clipboard
            .rows()
            .iter()
            .take(CLIPBOARD_ROWS)
            .enumerate()
            .map(|(index, text)| ClipboardRow {
                index,
                text: text.clone(),
                preview: preview(text),
            })
            .collect(),
        version: version.to_string(),
        fn_key: false,
        fn_trusted: false,
        processed: crate::core::models::read_processed(store),
        style: crate::core::models::read_style(store),
        insights: crate::core::insights::compute(
            &history.rows,
            crate::core::models::read_typing_wpm(store),
        ),
        inputs: crate::inputs::list(),
        dictionary: crate::core::dictionary::Dictionary::load(store),
        snippets: crate::core::snippets::Snippets::load(store).rows,
        categories: crate::core::polish::AppCategory::ALL
            .into_iter()
            .map(|category| {
                let style = crate::core::models::read_category_style(store, category);
                CategoryRow {
                    id: category.id().to_string(),
                    label: category.label().to_string(),
                    style: style.id().to_string(),
                    offered: crate::core::polish::DictationStyle::ALL
                        .into_iter()
                        .filter(|style| style.available_in(category))
                        .map(|style| style.id().to_string())
                        .collect(),
                }
            })
            .collect(),
        cloud: {
            let cloud = crate::core::cloud::Cloud::load(store);
            CloudView {
                speech: cloud.speech.clone(),
                polish: cloud.polish.clone(),
                providers: crate::core::cloud::VENDORS
                    .into_iter()
                    .map(|vendor| {
                        let account = cloud.account(vendor.id).cloned().unwrap_or_default();
                        ProviderRow {
                            id: vendor.id.to_string(),
                            label: vendor.label.to_string(),
                            has_key: !account.key.trim().is_empty(),
                            stt_model: account.stt_model,
                            chat_model: account.chat_model,
                            default_stt: vendor.stt_model.to_string(),
                            default_chat: vendor.chat_model.to_string(),
                        }
                    })
                    .collect(),
            }
        },
        styles: crate::core::polish::DictationStyle::ALL
            .into_iter()
            .map(|style| StyleRow {
                id: style.id().to_string(),
                label: style.label().to_string(),
                detail: style.detail().to_string(),
            })
            .collect(),
    }
}

fn row(state: HotkeyState) -> HotkeyRow {
    HotkeyRow {
        spec: state.spec,
        label: if state.label.is_empty() {
            "Not set".to_string()
        } else {
            state.label
        },
        detail: state.detail,
        registered: state.registered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::hotkey::HotkeyState;

    fn state(spec: &str) -> HotkeyState {
        HotkeyState {
            spec: spec.to_string(),
            label: spec.to_string(),
            detail: String::new(),
            registered: true,
        }
    }

    #[test]
    fn the_snapshot_caps_the_rows_the_tab_shows() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new(dir.path());
        for i in 0..20 {
            history.push(format!("row {i}"), "Mail".to_string());
        }
        let mut clipboard = ClipboardHistory::new(dir.path());
        for i in 0..9 {
            clipboard.push(format!("clip {i}"));
        }

        let snapshot = snapshot(
            dir.path(),
            vec![state("ctrl+space")],
            ("Ready".into(), false),
            "0.1.0",
        );
        assert_eq!(snapshot.history.len(), HISTORY_ROWS);
        assert_eq!(snapshot.history[0].text, "row 19");
        assert_eq!(snapshot.clipboard.len(), CLIPBOARD_ROWS);
        assert_eq!(snapshot.clipboard[0].text, "clip 8");
        assert_eq!(snapshot.clipboard[0].index, 0);
    }

    #[test]
    fn an_unset_chord_reads_as_not_set_rather_than_empty() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = snapshot(
            dir.path(),
            vec![HotkeyState::unset()],
            ("Waiting".into(), false),
            "0.1.0",
        );
        assert_eq!(snapshot.hotkeys[0].label, "Not set");
        assert!(!snapshot.hotkeys[0].registered);
    }

    #[test]
    fn a_refused_chord_is_reported_as_unregistered() {
        let dir = tempfile::tempdir().unwrap();
        let mut refused = state("ctrl+space");
        refused.registered = false;
        let snapshot = snapshot(dir.path(), vec![refused], (String::new(), false), "0.1.0");
        assert!(!snapshot.hotkeys[0].registered);
        assert_eq!(snapshot.hotkeys[0].label, "ctrl+space");
    }
}
