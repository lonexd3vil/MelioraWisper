//! Voice-activity segmentation of the open microphone.
//!
//! The capture is read in 20 ms frames. A frame is voice when it stands clearly
//! above the room's own noise floor, which is tracked as the take goes (fast
//! down, slow up), so a fan or a café does not count as talking. A segment
//! closes when the person has been quiet for the engine's pause (about two
//! seconds), or at the engine's longest window for a speaker who never stops,
//! cut at the quietest moment of its last second so a word is not split.
//!
//! Segments are contiguous: each starts where the last one ended, so the
//! segments of a take add up to the whole take and nothing between them is
//! dropped. A segment with no voice in it is still reported, marked silent,
//! and the queue skips it instead of spending a request on a quiet room.

use std::ops::Range;
use std::time::Duration;

use crate::core::engines::EngineProfile;

/// One frame of analysis.
const FRAME_SECONDS: f32 = 0.02;
/// Below this a frame is never voice, however quiet the room.
const ABSOLUTE_FLOOR: f32 = 0.006;
/// How far above the room a frame has to be to count as voice (~10 dB).
const ABOVE_ROOM: f32 = 3.2;
/// How fast the floor creeps up toward a louder room, per frame.
const FLOOR_RISE: f32 = 0.004;
/// A segment needs this many voiced frames to be worth transcribing (60 ms),
/// so a click or a cough on its own is not a request.
const MIN_VOICED_FRAMES: usize = 3;
/// How far back from the ceiling a forced cut may look for a quiet moment.
const CUT_LOOKBACK_SECONDS: f32 = 1.0;
/// Audio kept after the last voiced frame when a pause closes a segment, so
/// a trailing consonant is in the segment that holds its word.
const PAUSE_TAIL_SECONDS: f32 = 0.35;

/// One closed segment: a sample range of the interleaved capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub range: Range<usize>,
    pub voiced: bool,
}

/// The cut rules for one take.
#[derive(Debug, Clone)]
pub struct Segmenter {
    channels: usize,
    rate: u32,
    min_segment: usize,
    max_segment: usize,
    pause: usize,
    /// Where the next unread frame starts.
    cursor: usize,
    /// Where the open segment starts.
    start: usize,
    /// Where the last voiced frame of the open segment ended.
    last_voice_end: Option<usize>,
    voiced_frames: usize,
    floor: f32,
    /// (frame end, level) for the open segment, for the quietest forced cut.
    levels: Vec<(usize, f32)>,
}

impl Segmenter {
    pub fn new(profile: &EngineProfile, channels: usize, rate: u32) -> Self {
        let channels = channels.max(1);
        let samples = |d: Duration| (d.as_secs_f32() * rate as f32) as usize * channels;
        Self {
            channels,
            rate,
            min_segment: samples(profile.min_segment),
            max_segment: samples(profile.max_segment).max(samples(Duration::from_secs(1))),
            pause: samples(profile.pause),
            cursor: 0,
            start: 0,
            last_voice_end: None,
            voiced_frames: 0,
            floor: 0.003,
            levels: Vec::new(),
        }
    }

    fn frame_len(&self) -> usize {
        ((FRAME_SECONDS * self.rate as f32) as usize).max(1) * self.channels
    }

    /// Where the open segment starts: everything before it is in a segment
    /// already handed out.
    pub fn open_from(&self) -> usize {
        self.start
    }

    /// Read every whole frame of [samples] past the cursor, and return the
    /// segments that closed. [samples] is the whole take so far.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Segment> {
        let frame = self.frame_len();
        let mut closed = Vec::new();
        while self.cursor + frame <= samples.len() {
            let end = self.cursor + frame;
            let level = rms(&samples[self.cursor..end]);
            self.cursor = end;
            self.read_frame(end, level, &mut closed);
        }
        closed
    }

    fn read_frame(&mut self, end: usize, level: f32, closed: &mut Vec<Segment>) {
        let threshold = (self.floor * ABOVE_ROOM).max(ABSOLUTE_FLOOR);
        let voice = level > threshold;
        // The floor follows the room, never the voice.
        if level < self.floor {
            self.floor = level.max(0.0002);
        } else if !voice {
            self.floor += (level - self.floor) * FLOOR_RISE;
        }
        self.levels.push((end, level));
        if voice {
            self.voiced_frames += 1;
            self.last_voice_end = Some(end);
        }

        let length = end - self.start;
        // A pause long enough, after enough speech: close at the pause.
        if let Some(voice_end) = self.last_voice_end {
            if end - voice_end >= self.pause
                && voice_end - self.start >= self.min_segment
                && self.voiced_frames >= MIN_VOICED_FRAMES
            {
                let tail = (PAUSE_TAIL_SECONDS * self.rate as f32) as usize * self.channels;
                let cut = (voice_end + tail).min(end);
                self.close(cut, true, closed);
                return;
            }
        }
        // A long stretch of room with nothing said: hand it out as silent so
        // the open segment does not hold a minute of nothing.
        if self.voiced_frames == 0 && length >= self.max_segment {
            self.close(end, false, closed);
            return;
        }
        // The ceiling: cut at the quietest frame of the last second.
        if length >= self.max_segment {
            let lookback = (CUT_LOOKBACK_SECONDS * self.rate as f32) as usize * self.channels;
            let earliest = end
                .saturating_sub(lookback)
                .max(self.start + self.min_segment);
            let cut = self
                .levels
                .iter()
                .filter(|(at, _)| *at >= earliest)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(at, _)| *at)
                .unwrap_or(end);
            let voiced = self.voiced_frames >= MIN_VOICED_FRAMES;
            self.close(cut, voiced, closed);
        }
    }

    /// Close the open segment at [cut] and carry what is after it into the
    /// next one.
    fn close(&mut self, cut: usize, voiced: bool, closed: &mut Vec<Segment>) {
        let cut = cut - cut % self.channels;
        closed.push(Segment {
            range: self.start..cut,
            voiced,
        });
        self.start = cut;
        // Frames already read past the cut belong to the next segment.
        let carried: Vec<(usize, f32)> = self
            .levels
            .iter()
            .copied()
            .filter(|(at, _)| *at > cut)
            .collect();
        let threshold = (self.floor * ABOVE_ROOM).max(ABSOLUTE_FLOOR);
        self.voiced_frames = carried.iter().filter(|(_, l)| *l > threshold).count();
        self.last_voice_end = carried
            .iter()
            .filter(|(_, l)| *l > threshold)
            .map(|(at, _)| *at)
            .next_back();
        self.levels = carried;
    }

    /// The take is over: hand out whatever is left after the last cut,
    /// including a partial frame. `None` when nothing is left.
    pub fn finish(&mut self, samples: &[f32]) -> Option<Segment> {
        let mut closed = self.push(samples);
        debug_assert!(closed.len() <= 2);
        let end = samples.len() - samples.len() % self.channels;
        let tail = (end > self.start).then_some(Segment {
            range: self.start..end,
            voiced: self.voiced_frames >= MIN_VOICED_FRAMES,
        });
        self.start = end;
        self.cursor = end;
        self.voiced_frames = 0;
        self.last_voice_end = None;
        self.levels.clear();
        // A cut found while reading the last frames comes before the tail;
        // the caller gets them merged, which keeps the order trivially.
        match (closed.pop(), tail) {
            (Some(last), Some(tail)) => {
                let first = closed
                    .first()
                    .map(|s| s.range.start)
                    .unwrap_or(last.range.start);
                Some(Segment {
                    range: first..tail.range.end,
                    voiced: last.voiced || tail.voiced || closed.iter().any(|s| s.voiced),
                })
            }
            (Some(last), None) => Some(last),
            (None, tail) => tail,
        }
    }
}

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 16_000;

    fn profile() -> EngineProfile {
        EngineProfile::for_engine("phonon-2", Some(false))
    }

    fn voice(seconds: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize)
            .map(|i| 0.25 * ((i as f32) * 0.07).sin() * (1.0 + 0.3 * ((i as f32) * 0.003).sin()))
            .collect()
    }

    fn room(seconds: f32) -> Vec<f32> {
        // Quiet hiss, well under the voice.
        let mut x: u32 = 12345;
        (0..(seconds * RATE as f32) as usize)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                ((x as f32 / u32::MAX as f32) - 0.5) * 0.004
            })
            .collect()
    }

    fn seconds(samples: usize) -> f32 {
        samples as f32 / RATE as f32
    }

    /// Feed [take] in 100 ms reads, the way the recorder polls.
    fn run(segmenter: &mut Segmenter, take: &[f32]) -> Vec<Segment> {
        let mut out = Vec::new();
        let step = RATE as usize / 10;
        let mut upto = 0;
        while upto < take.len() {
            upto = (upto + step).min(take.len());
            out.extend(segmenter.push(&take[..upto]));
        }
        out
    }

    #[test]
    fn a_two_second_pause_closes_a_segment() {
        let mut take = voice(3.0);
        take.extend(room(2.5));
        take.extend(voice(2.0));
        let mut segmenter = Segmenter::new(&profile(), 1, RATE);
        let closed = run(&mut segmenter, &take);
        assert_eq!(closed.len(), 1, "{closed:?}");
        let first = &closed[0];
        assert!(first.voiced);
        assert_eq!(first.range.start, 0);
        let end = seconds(first.range.end);
        assert!((3.0..3.6).contains(&end), "cut at {end}");
    }

    #[test]
    fn a_breath_between_clauses_does_not_cut() {
        let mut take = voice(2.0);
        take.extend(room(0.8));
        take.extend(voice(2.0));
        take.extend(room(1.0));
        let mut segmenter = Segmenter::new(&profile(), 1, RATE);
        assert!(run(&mut segmenter, &take).is_empty());
    }

    #[test]
    fn a_speaker_who_never_pauses_is_cut_at_the_window() {
        let take = voice(20.0);
        let profile = profile();
        let mut segmenter = Segmenter::new(&profile, 1, RATE);
        let closed = run(&mut segmenter, &take);
        assert!(closed.len() >= 2, "{closed:?}");
        for segment in &closed {
            let length = seconds(segment.range.len());
            assert!(
                length <= profile.max_segment.as_secs_f32() + 0.11,
                "{length}"
            );
            assert!(
                length >= profile.max_segment.as_secs_f32() - 1.1,
                "{length}"
            );
        }
    }

    #[test]
    fn segments_cover_the_whole_take_in_order() {
        let mut take = Vec::new();
        for _ in 0..4 {
            take.extend(voice(2.5));
            take.extend(room(2.2));
        }
        take.extend(voice(1.2));
        let mut segmenter = Segmenter::new(&profile(), 1, RATE);
        let mut segments = run(&mut segmenter, &take);
        segments.extend(segmenter.finish(&take));
        assert_eq!(segments.len(), 5, "{segments:?}");
        let mut at = 0;
        for segment in &segments {
            assert_eq!(segment.range.start, at, "contiguous");
            assert!(segment.voiced);
            at = segment.range.end;
        }
        assert_eq!(at, take.len(), "nothing dropped at the end");
    }

    #[test]
    fn a_quiet_room_is_not_voice() {
        let take = room(25.0);
        let mut segmenter = Segmenter::new(&profile(), 1, RATE);
        let mut segments = run(&mut segmenter, &take);
        segments.extend(segmenter.finish(&take));
        assert!(!segments.is_empty());
        assert!(segments.iter().all(|segment| !segment.voiced));
    }

    #[test]
    fn a_short_take_is_one_segment_at_the_finish() {
        let take = voice(0.9);
        let mut segmenter = Segmenter::new(&profile(), 1, RATE);
        assert!(run(&mut segmenter, &take).is_empty());
        let tail = segmenter.finish(&take).expect("the words are not lost");
        assert_eq!(tail.range, 0..take.len());
        assert!(tail.voiced);
        assert!(segmenter.finish(&take).is_none(), "finished once");
    }

    #[test]
    fn stereo_cuts_land_on_a_frame() {
        let mono = {
            let mut take = voice(3.0);
            take.extend(room(2.5));
            take
        };
        let stereo: Vec<f32> = mono.iter().flat_map(|v| [*v, *v]).collect();
        let mut segmenter = Segmenter::new(&profile(), 2, RATE);
        let closed = segmenter.push(&stereo);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].range.end % 2, 0);
    }
}
