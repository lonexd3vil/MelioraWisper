//! What the history says about how someone dictates.
//!
//! Speaking speed is the raw transcript's word count over the seconds spoken —
//! before polish, so a rewrite that shortens or lengthens the words cannot
//! change how fast the person talked. It is set against their typing speed,
//! which they enter because Wispr cannot see them type.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::core::history::HistoryRow;

/// A typing speed to compare against until the person enters theirs: the
/// commonly quoted average for a keyboard.
pub const DEFAULT_TYPING_WPM: u32 = 40;

/// Takes shorter than this say nothing about speed: a tap, a cough.
const MIN_TAKE_SECONDS: f32 = 2.0;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Insights {
    pub speaking_wpm: u32,
    pub typing_wpm: u32,
    /// Speaking over typing, one decimal; 0 until there is a measured take.
    pub speedup: f32,
    /// Takes the speed was measured over.
    pub measured: usize,
    pub today: usize,
    /// "14:00 – 15:00": the hour today's dictations cluster in, or empty.
    pub peak: String,
    pub date: String,
}

/// The date part of a row's `at` ("2026-12-02 11:24").
fn day(row: &HistoryRow) -> &str {
    row.at.split(' ').next().unwrap_or("")
}

fn hour(row: &HistoryRow) -> Option<u32> {
    row.at
        .split(' ')
        .nth(1)?
        .split(':')
        .next()?
        .parse::<u32>()
        .ok()
        .filter(|hour| *hour < 24)
}

pub fn compute(rows: &[HistoryRow], typing_wpm: u32, date: &str) -> Insights {
    let timed: Vec<&HistoryRow> = rows
        .iter()
        .filter(|row| row.seconds >= MIN_TAKE_SECONDS && row.raw_words > 0)
        .collect();
    let words: u32 = timed.iter().map(|row| row.raw_words).sum();
    let seconds: f32 = timed.iter().map(|row| row.seconds).sum();
    let speaking = if seconds > 0.0 {
        (words as f32 / (seconds / 60.0)).round() as u32
    } else {
        0
    };
    let typing = typing_wpm.max(1);
    let todays: Vec<&HistoryRow> = rows.iter().filter(|row| day(row) == date).collect();
    let mut hours = [0u32; 24];
    for row in &todays {
        if let Some(hour) = hour(row) {
            hours[hour as usize] += 1;
        }
    }
    let peak = hours
        .iter()
        .enumerate()
        .max_by_key(|(hour, count)| (**count, std::cmp::Reverse(*hour)))
        .filter(|(_, count)| **count > 1)
        .map(|(hour, _)| format!("{hour:02}:00 – {:02}:00", (hour + 1) % 24))
        .unwrap_or_default();
    Insights {
        speaking_wpm: speaking,
        typing_wpm: typing,
        speedup: if speaking > 0 {
            ((speaking as f32 / typing as f32) * 10.0).round() / 10.0
        } else {
            0.0
        },
        measured: timed.len(),
        today: todays.len(),
        peak,
        date: date.to_string(),
    }
}

/// One day's summary, kept so opening Settings does not ask the model again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Summary {
    pub date: String,
    /// How many dictations it was written from; a new one makes it stale.
    pub count: usize,
    pub text: String,
}

fn summary_path(store: &Path) -> std::path::PathBuf {
    store.join("daily_summary.json")
}

pub fn read_summary(store: &Path) -> Summary {
    std::fs::read_to_string(summary_path(store))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn write_summary(store: &Path, summary: &Summary) {
    if let Ok(raw) = serde_json::to_string(summary) {
        let path = summary_path(store);
        let _ = std::fs::write(&path, raw);
        crate::core::restrict_file(&path);
    }
}

pub const SUMMARY_SYSTEM: &str = "You read one person's dictations from a single day and say what \
their day was about. Reply with one or two plain sentences: the main topics, and anything that \
came up more than once or sounds unresolved. Name things the way the person did. No greeting, no \
list, no quotation marks, no advice.";

/// The day's words, newest last, trimmed to what one request can carry.
pub fn transcript_for(rows: &[HistoryRow], date: &str, max_chars: usize) -> String {
    let mut lines: Vec<String> = rows
        .iter()
        .filter(|row| day(row) == date)
        .map(|row| format!("[{}] {}", row.at.rsplit(' ').next().unwrap_or(""), row.text.trim()))
        .collect();
    lines.reverse();
    // Oldest first in the prompt, but when the day is longer than a request
    // can carry it is the morning that is dropped, not the latest words.
    let mut kept = Vec::new();
    let mut size = 0;
    for line in lines.into_iter().rev() {
        if size + line.len() > max_chars {
            break;
        }
        size += line.len() + 1;
        kept.push(line);
    }
    kept.reverse();
    kept.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(at: &str, words: u32, seconds: f32) -> HistoryRow {
        HistoryRow {
            text: "x".into(),
            app: "Notes".into(),
            at: at.into(),
            raw_words: words,
            seconds,
        }
    }

    #[test]
    fn speed_is_raw_words_over_seconds_and_ignores_taps() {
        let rows = [
            row("2026-12-02 10:00", 60, 30.0),
            row("2026-12-02 10:30", 30, 15.0),
            row("2026-12-02 11:00", 3, 0.5),
        ];
        let insights = compute(&rows, 40, "2026-12-02");
        assert_eq!(insights.speaking_wpm, 120);
        assert_eq!(insights.measured, 2);
        assert_eq!(insights.speedup, 3.0);
        assert_eq!(insights.today, 3);
        assert_eq!(insights.peak, "10:00 – 11:00");
    }

    #[test]
    fn the_peak_is_the_busiest_hour_of_the_day() {
        let rows = [
            row("2026-12-02 14:05", 5, 3.0),
            row("2026-12-02 14:40", 5, 3.0),
            row("2026-12-02 09:00", 5, 3.0),
            row("2026-12-01 09:00", 5, 3.0),
        ];
        assert_eq!(compute(&rows, 40, "2026-12-02").peak, "14:00 – 15:00");
    }

    #[test]
    fn rows_saved_before_timing_existed_count_as_dictations_only() {
        let rows = [row("2026-12-02 10:00", 0, 0.0)];
        let insights = compute(&rows, 40, "2026-12-02");
        assert_eq!(insights.speaking_wpm, 0);
        assert_eq!(insights.speedup, 0.0);
        assert_eq!(insights.today, 1);
    }

    #[test]
    fn the_transcript_is_one_day_in_order_and_bounded() {
        let mut a = row("2026-12-02 10:00", 1, 3.0);
        a.text = "first".into();
        let mut b = row("2026-12-02 11:00", 1, 3.0);
        b.text = "second".into();
        let text = transcript_for(&[b, a], "2026-12-02", 1000);
        assert!(text.find("first").unwrap() < text.find("second").unwrap());
        assert!(transcript_for(&[row("2026-12-01 10:00", 1, 3.0)], "2026-12-02", 1000).is_empty());
    }

    #[test]
    fn a_summary_round_trips_through_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let summary = Summary {
            date: "2026-12-02".into(),
            count: 3,
            text: "Mostly the release.".into(),
        };
        write_summary(dir.path(), &summary);
        assert_eq!(read_summary(dir.path()), summary);
    }
}
