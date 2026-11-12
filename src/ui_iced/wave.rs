//! The tape: the pill's waveform, as numbers.
//!
//! Every function here is pure arithmetic on meter frames — no canvas, no
//! window, no framework — so the shape of the row is testable without a screen
//! and the renderer only has to place what it is handed. This is the same model
//! the GPUI pill used (`src/ui/mod.rs`), lifted out so the iced pill draws the
//! identical row: one column per time slice, newest at the right edge, bars
//! mirrored about the column's middle line, a contour mark floating above the
//! peaks, and the whole row folding into a ring while the words are polished.

use std::time::Duration;

use crate::core::LevelFrame;

/// A column is a bar plus the gap after it, so the row travels at a fixed pitch
/// whatever the bars do — the one thing a row of level bars cannot do, and the
/// reason a dictation pill usually reads as a bar chart rather than a waveform.
pub const BAR: f32 = 3.;
pub const PITCH: f32 = 4.;
/// How many columns fit, and the one extra that is always emerging past the
/// right edge, so a new reading arrives without leaving a hole.
pub const VISIBLE: usize = 26;
pub const COLUMNS: usize = VISIBLE + 1;
pub const VIEW: f32 = PITCH * VISIBLE as f32;
/// The dot left of the tape that says the microphone is open, and its gap.
pub const DOT: f32 = 4.;
pub const GAP: f32 = 4.;
/// The height of a column: a bar mirrored about the middle line, with room
/// above and below for the contour marks.
pub const COLUMN: f32 = 34.;
pub const BAR_MIN: f32 = 3.;
pub const BAR_SPAN: f32 = 18.;
pub const CAP_HEIGHT: f32 = 1.5;
pub const CAP_GAP: f32 = 1.6;
/// How often the tape takes a reading: fast enough that a syllable is a shape
/// rather than a column, slow enough that the row travels instead of flickering.
pub const SLICE_SECONDS: f32 = 0.055;
/// How long a silence lasts before the row settles into its resting arc, and how
/// long that settle takes: longer than the gaps inside a sentence, so a comma
/// never swaps the tape out, short enough to still read as a pause.
pub const IDLE_AFTER: Duration = Duration::from_millis(700);
pub const IDLE_SECONDS: f32 = 0.25;
/// The ring the tape folds into while the words are polished.
pub const RING_RADIUS: f32 = 14.5;
pub const RING_DOT: f32 = 2.2;
pub const COLLAPSE_SECONDS: f32 = 0.22;
pub const RING_HEAD: f32 = 0.16;
pub const RING_SPIN: f32 = 1.6;

/// One column of the tape: how loud, where in the spectrum, and how high the
/// voice was.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Slice {
    pub level: f32,
    pub band: f32,
    /// 0 at the bottom of a voice, 1 at the top; 0.5 is unvoiced, so a consonant
    /// has a colour without claiming a pitch.
    pub pitch: f32,
}

/// A bar's drawn height, and its top and bottom edges inside the column.
pub fn bar_edges(level: f32) -> (f32, f32, f32) {
    let height = BAR_MIN + BAR_SPAN * level.clamp(0.0, 1.0);
    let top = (COLUMN - height) / 2.0;
    (height, top, top + height)
}

/// The top edge of a peak cap: a short mark held clear of the bar itself.
pub fn cap_top(peak: f32, above: bool) -> f32 {
    let (_, top, bottom) = bar_edges(peak);
    if above {
        top - CAP_GAP - CAP_HEIGHT
    } else {
        bottom + CAP_GAP
    }
}

/// Where in the spectrum a frame sits: 0 at the deepest band, 1 at the
/// brightest, weighted by how much each band carries.
pub fn centroid(levels: &[f32; 5]) -> f32 {
    let total: f32 = levels.iter().map(|level| level.clamp(0.0, 1.0)).sum();
    if total <= 0.0005 {
        return 0.35;
    }
    let weighted: f32 = levels
        .iter()
        .enumerate()
        .map(|(index, level)| index as f32 * level.clamp(0.0, 1.0))
        .sum();
    (weighted / total / (levels.len() - 1) as f32).clamp(0.0, 1.0)
}

/// The tape's newest column from one meter frame.
pub fn reading(levels: &[f32; 5], rms: f32, pitch: f32) -> Slice {
    let strongest = levels.iter().copied().fold(0.0, f32::max).clamp(0.0, 1.0);
    let presence = 0.65 + 0.35 * rms.clamp(0.0, 1.0);
    Slice {
        level: (strongest.powf(0.8) * presence).clamp(0.0, 1.0),
        band: centroid(levels),
        pitch: tone_of(pitch),
    }
}

/// Where a fundamental sits on the 0–1 tone scale, log-spaced over 80–400 Hz.
pub fn tone_of(pitch_hz: f32) -> f32 {
    if pitch_hz <= 0.0 {
        return 0.5;
    }
    const LOW_HZ: f32 = 80.0;
    const HIGH_HZ: f32 = 400.0;
    ((pitch_hz / LOW_HZ).log2() / (HIGH_HZ / LOW_HZ).log2()).clamp(0.0, 1.0)
}

/// The row with no audio behind it: a smooth arc, tallest in the middle.
pub fn arc_at(position: f32) -> f32 {
    let wave = (std::f32::consts::PI * position.clamp(0.0, 1.0))
        .sin()
        .clamp(0.0, 1.0);
    0.12 + 0.88 * wave.powf(1.3)
}

/// A column of the arc's lift: its slow breath, and while the desktop is working
/// on the words, a light running from one end of the row to the other.
pub fn arc_lift(position: f32, phase: f32, working: bool) -> f32 {
    let breath = 1.0 + 0.07 * phase.sin();
    if !working {
        return breath;
    }
    let travel = (phase / std::f32::consts::TAU * 1.6 - 0.3).clamp(0.0, 1.0);
    let head = (-((position - travel) / 0.16).powi(2)).exp();
    breath * (0.5 + 0.8 * head)
}

/// How far the tape has slid left inside its window: a whole slice of travel is
/// exactly one pitch, so the reset lands on the column just pushed.
pub fn scroll_offset(slice: f32, rest: f32) -> f32 {
    PITCH * (slice / SLICE_SECONDS).clamp(0.0, 1.0) * (1.0 - rest.clamp(0.0, 1.0))
}

/// One reading in, one column out.
pub fn push_slice(tape: &mut [Slice], live: Slice) {
    if tape.is_empty() {
        return;
    }
    tape.rotate_left(1);
    let last = tape.len() - 1;
    tape[last] = live;
}

/// One column's loudness, rounded over its neighbours: 0.25, 0.5, 0.25.
pub fn tape_level(tape: &[Slice; COLUMNS], index: usize) -> f32 {
    let at = |step: isize| {
        let index = step.clamp(0, COLUMNS as isize - 1) as usize;
        tape[index].level
    };
    let index = index as isize;
    (0.25 * at(index - 1) + 0.5 * at(index) + 0.25 * at(index + 1)).clamp(0.0, 1.0)
}

/// The loudness contour: each mark is the loudest of itself and its neighbours,
/// so a peak leaves a line floating above the bars as they fall away from it.
pub fn contour_of(tape: &[Slice; COLUMNS]) -> [f32; COLUMNS] {
    std::array::from_fn(|index| {
        let from = index.saturating_sub(1);
        let to = (index + 1).min(COLUMNS - 1);
        tape[from..=to]
            .iter()
            .map(|slice| slice.level)
            .fold(0.0, f32::max)
    })
}

/// The tape a fresh pill starts with: the resting arc, oldest first.
pub fn resting_tape() -> [Slice; COLUMNS] {
    std::array::from_fn(|index| {
        let position = (index as f32 + 0.5) / COLUMNS as f32;
        Slice {
            level: arc_at(position),
            band: 0.35,
            pitch: 0.5,
        }
    })
}

/// The newest reading, eased toward the meter so a frame that catches the voice
/// mid-word does not make the last column jump.
pub fn ease_toward(tape: &[Slice; COLUMNS], frame: &LevelFrame) -> Slice {
    let target = reading(&frame.bands, frame.rms, frame.pitch);
    let last = tape[COLUMNS - 1];
    Slice {
        level: last.level + (target.level - last.level) * 0.55,
        band: last.band + (target.band - last.band) * 0.55,
        pitch: last.pitch + (target.pitch - last.pitch) * 0.55,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bar_and_its_caps_stay_inside_the_column() {
        for level in [0.0, 0.25, 0.5, 1.0] {
            let (height, top, bottom) = bar_edges(level);
            assert!((BAR_MIN - 0.001..=BAR_MIN + BAR_SPAN + 0.001).contains(&height));
            assert!(top >= 0.0 && bottom <= COLUMN);
            assert!(cap_top(level, true) >= 0.0);
            assert!(cap_top(level, false) <= COLUMN);
        }
    }

    #[test]
    fn a_bar_is_mirrored_about_the_middle_line() {
        let (_, top, bottom) = bar_edges(0.6);
        assert!((top + bottom - COLUMN).abs() < 0.001);
    }

    #[test]
    fn silence_reads_as_the_resting_arc() {
        let tape = resting_tape();
        let middle = tape[COLUMNS / 2].level;
        assert!(middle > tape[0].level && middle > tape[COLUMNS - 1].level);
        assert!(tape[0].level > 0.0);
    }

    #[test]
    fn the_tape_travels_exactly_one_pitch_per_slice() {
        assert!((scroll_offset(0.0, 0.0)).abs() < 0.001);
        assert!((scroll_offset(SLICE_SECONDS, 0.0) - PITCH).abs() < 0.001);
        assert!(scroll_offset(SLICE_SECONDS, 1.0).abs() < 0.001);
    }

    #[test]
    fn a_new_reading_opens_at_the_right_edge() {
        let mut tape = resting_tape();
        // After one push the row has moved one column left, so what was in
        // column 1 is now in column 0.
        let second = tape[1];
        push_slice(
            &mut tape,
            Slice {
                level: 0.9,
                band: 0.5,
                pitch: 0.5,
            },
        );
        assert_eq!(tape[0], second);
        assert!((tape[COLUMNS - 1].level - 0.9).abs() < 0.001);
    }

    #[test]
    fn an_unvoiced_frame_has_a_colour_without_claiming_a_pitch() {
        assert!((tone_of(0.0) - 0.5).abs() < 0.001);
        assert!(tone_of(80.0) < 0.01);
        assert!(tone_of(400.0) > 0.99);
        assert!(tone_of(160.0) > 0.4 && tone_of(160.0) < 0.6);
    }
}
