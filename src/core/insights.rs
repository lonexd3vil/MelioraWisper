//! What the history says about how someone dictates.
//!
//! Speaking speed is the raw transcript's word count over the seconds spoken —
//! before polish, so a rewrite that shortens or lengthens the words cannot
//! change how fast the person talked. It is set against their typing speed,
//! which they enter because Wispr cannot see them type.

use serde::Serialize;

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
}

pub fn compute(rows: &[HistoryRow], typing_wpm: u32) -> Insights {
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
    Insights {
        speaking_wpm: speaking,
        typing_wpm: typing,
        speedup: if speaking > 0 {
            ((speaking as f32 / typing as f32) * 10.0).round() / 10.0
        } else {
            0.0
        },
        measured: timed.len(),
    }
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
        let insights = compute(&rows, 40);
        assert_eq!(insights.speaking_wpm, 120);
        assert_eq!(insights.measured, 2);
        assert_eq!(insights.speedup, 3.0);
    }

    #[test]
    fn rows_saved_before_timing_existed_count_as_dictations_only() {
        let rows = [row("2026-12-02 10:00", 0, 0.0)];
        let insights = compute(&rows, 40);
        assert_eq!(insights.speaking_wpm, 0);
        assert_eq!(insights.speedup, 0.0);
    }

}
