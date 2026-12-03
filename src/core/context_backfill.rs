//! One-time hand-over of what was dictated before the desktop could be told.
//!
//! The desktop learns from dictation as it happens (`post_context`), but a
//! person who has used Wisper for weeks has a history it never saw. This sends
//! that history once, in small batches, and leaves a marker so it is never sent
//! again. It reads only `history.json`, the same list the History panel shows
//! and the person can clear, and sends the text and time of each row.

use std::path::Path;

use serde_json::json;

use crate::core::bridge::Bridge;

const MARKER: &str = "context-backfill.done";
const BATCH: usize = 40;

/// Sends the existing history to the desktop once. Returns how many rows were
/// accepted, or None when there was nothing to do or the desktop refused (in
/// which case no marker is written and it is tried again next launch).
pub fn run_once(store: &Path, data_root: &Path) -> Option<usize> {
    let marker = store.join(MARKER);
    if marker.exists() {
        return None;
    }
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(store.join("history.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let events: Vec<serde_json::Value> = rows
        .iter()
        .filter_map(|row| {
            let text = row.get("text")?.as_str()?.trim();
            let at = row.get("at")?.as_str()?.trim();
            if text.is_empty() || at.is_empty() {
                return None;
            }
            Some(json!({ "kind": "dictation", "text": text, "at": at }))
        })
        .collect();
    if events.is_empty() {
        let _ = std::fs::write(&marker, b"empty");
        return None;
    }
    let bridge = Bridge::connect(data_root).ok()?;
    let mut accepted = 0usize;
    // Oldest first, so the desktop's log and the memory agent see them in the
    // order they were said.
    for chunk in events.iter().rev().collect::<Vec<_>>().chunks(BATCH) {
        let batch: Vec<&serde_json::Value> = chunk.iter().copied().collect();
        let body = json!({ "events": batch });
        let answer = bridge.post_context_events(&body).ok()?;
        accepted += answer.get("accepted").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    }
    let _ = std::fs::write(&marker, accepted.to_string());
    Some(accepted)
}
