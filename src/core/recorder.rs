//! Local microphone capture for transcribe-only extensions.
//!
//! The desktop owns capture for `/v1/voice`; this recorder exists so an
//! extension that only needs text can own its own microphone instead. `cpal`
//! is the portable substrate: CoreAudio on macOS, WASAPI on Windows. The first
//! capture call raises the OS microphone prompt — there is no separate
//! permission API to call first.
//!
//! The stream thread is deliberately self-contained. `cpal::Stream` is not
//! `Send` on every backend, so the stream is built, played and dropped on one
//! thread; the caller only sends a stop and waits for the finished WAV.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::core::LevelFrame;

const TARGET_RATE: u32 = 16_000;

/// The most captured audio one meter frame will fold in.
///
/// A frame describes the newest samples, not a window of the take: the
/// envelopes below carry the history, and this only bounds how much of a
/// backlog a stalled reader replays in one call. Five seconds is more than a
/// pill ever falls behind by.
pub const METER_SECONDS: u32 = 5;

/// The five bands the pill's waveform is drawn from, in Hz, low to high.
///
/// Log-spaced across the range a voice occupies, so chest tone lights the
/// first bars, vowels the middle, and sibilance the last: a spectrum shape
/// with a direction in it, rather than five copies of one loudness number.
const BAND_CENTRES: [f32; 5] = [120.0, 313.0, 817.0, 2_130.0, 5_557.0];

/// Envelope ballistics, in seconds of time constant.
///
/// A meter has to rise on the first syllable and fall slowly enough to read as
/// a shape instead of a flicker: 12 ms up and 180 ms down is the classic VU
/// compromise. Bands rise faster still, so a plosive registers inside a frame,
/// and fall slower than the level, so the row keeps its shape between words.
const ATTACK_SECONDS: f32 = 0.012;
const RELEASE_SECONDS: f32 = 0.18;
const BAND_ATTACK_SECONDS: f32 = 0.008;
const BAND_RELEASE_SECONDS: f32 = 0.14;

/// The room's own level is measured, not assumed: every microphone and every
/// room hiss differently, and a fixed floor either draws the hiss or hides a
/// whisper. A frame has to stand [GATE_DB] above the tracked floor before it is
/// a voice at all, and [SPAN_DB] above that reads as full scale.
const GATE_DB: f32 = 5.0;
const SPAN_DB: f32 = 22.0;

/// How the floor is measured: the quietest frame of the last [FLOOR_FRAMES]
/// (1.5 s at 60 Hz) plus a small bias. A quiet room therefore reads exactly 0,
/// and a fan that switches on becomes the new floor instead of a waveform.
const FLOOR_FRAMES: usize = 90;
const FLOOR_BIAS_DB: f32 = 2.0;
/// Where the floor starts, and the clamp it lives in: below -90 dBFS there is
/// nothing left to subtract, above -20 dBFS a "room" is really a voice.
const FLOOR_START_DB: f32 = -60.0;
const FLOOR_MIN_DB: f32 = -90.0;
const FLOOR_MAX_DB: f32 = -20.0;
/// A room that has not varied by more than [NOISE_DYNAMICS_DB] over the window,
/// while the frame itself sits within [NOISE_BAND_DB] of that window's quietest
/// point, is noise and not speech: it reads 0 instead of a ripple. Speech always
/// swings further than this, and a sustained vowel sits above the window's floor
/// rather than on it, so neither is mistaken for a room.
const NOISE_DYNAMICS_DB: f32 = 6.0;
const NOISE_BAND_DB: f32 = 6.0;

/// How fast a band's floor climbs back towards its own noise (dB a second), how
/// quickly it drops onto a quieter band (time constant), and how far below the
/// frame that is raising it the floor is allowed to stay. The margin is the
/// guarantee that a voice cannot become the floor it is measured against.
const FLOOR_RISE_DB: f32 = 2.5;
const FLOOR_FALL_SECONDS: f32 = 0.25;
const FLOOR_MARGIN_DB: f32 = 12.0;

/// Pitch: normalised autocorrelation over the last [PITCH_WINDOW] samples of the
/// signal decimated to [PITCH_RATE]. 8 kHz resolves 80–400 Hz in 20–100 samples
/// of lag, and a 32 ms window holds four periods of a 120 Hz voice.
const PITCH_RATE: f32 = 8_000.0;
const PITCH_WINDOW: usize = 256;
const PITCH_MIN_HZ: f32 = 80.0;
const PITCH_MAX_HZ: f32 = 400.0;
/// Below this normalised correlation the window is unvoiced — a consonant, a
/// click, a breath — so there is no pitch to report.
const PITCH_VOICING: f32 = 0.45;
/// Pitch is held for a few frames after voicing stops so a word's intonation does
/// not blink out between its syllables.
const PITCH_HOLD_FRAMES: u32 = 8;
/// One-pole smoothing on the pitch track: fast enough for a syllable's rise,
/// slow enough that the estimator's own jitter does not tint the bar.
const PITCH_SMOOTH_SECONDS: f32 = 0.035;

/// How narrow one band is. A quarter of an octave: wide enough that a voice
/// never falls between two bars, narrow enough that neighbouring bars are not
/// copies of one another.
const BAND_Q: f32 = 4.0;

/// Every band within 36 dB of the frame's loudest one gets a bar: the shape is
/// relative to the frame's own peak, because an absolute window pins every loud
/// band at full scale and the row reads flat exactly when someone is speaking.
/// The absolute loudness is [LevelFrame::rms], and a band has to clear its own
/// tracked floor by this much before it is part of the shape — a fifth of an
/// octave is noisier than the full band, so it asks for more than [GATE_DB].
const BAND_GATE_DB: f32 = GATE_DB + 4.0;
const BAND_SHAPE_DB: f32 = 36.0;

/// Speech is any frame that cleared the gate, and it keeps counting for a fifth
/// of a second after it falls, so the pill's dot does not blink between
/// syllables.
const SPEAKING_LEVEL: f32 = 0.02;
const SPEAKING_HOLD_FRAMES: u32 = 12;

/// A finished dictation is transcribed in fixed-length chunks while the mic is
/// open, so a long take never has to fit one finished-file request that outlives
/// the desktop's patience. Five seconds is the chunk the person asked for; the
/// final chunk of a turn is whatever audio arrived before the stop.
pub const TRANSCRIPTION_CHUNK_SECONDS: u32 = 5;

/// Realtime phrases. A phrase is cut at the quietest moment of a pause once it
/// is at least [PHRASE_MIN_SECONDS] long, and at the quietest moment available
/// once it reaches [PHRASE_MAX_SECONDS] even if the speaker never paused. Cutting
/// at a pause keeps a word from being split across two transcriptions, and the
/// ceiling stays inside the desktop's eight-second live window.
pub const PHRASE_MIN_SECONDS: f32 = 2.5;
pub const PHRASE_MAX_SECONDS: f32 = 7.5;

/// The window a pause is measured over, and how quiet it has to be.
const PAUSE_WINDOW_SECONDS: f32 = 0.03;
const PAUSE_LEVEL: f32 = 0.012;

/// Where to end the phrase that starts at sample [from], or `None` to wait.
///
/// [samples] are interleaved with [channels]; the answer is a sample index on a
/// frame boundary. Before the ceiling only a real pause qualifies; at the
/// ceiling the quietest window wins, so a speaker who never stops still gets a
/// phrase every few seconds.
pub fn phrase_cut(
    samples: &[f32],
    channels: usize,
    rate: u32,
    from: usize,
    min_seconds: f32,
    max_seconds: f32,
) -> Option<usize> {
    let channels = channels.max(1);
    let frame = |seconds: f32| (seconds * rate as f32) as usize * channels;
    let available = samples.len().saturating_sub(from);
    let min = frame(min_seconds);
    let max = frame(max_seconds);
    if available < min {
        return None;
    }
    let window = frame(PAUSE_WINDOW_SECONDS).max(channels);
    let end = from + available.min(max);
    let mut best: Option<(f32, usize)> = None;
    let mut at = from + min;
    while at + window <= end {
        let slice = &samples[at..at + window];
        let energy =
            (slice.iter().map(|value| value * value).sum::<f32>() / slice.len() as f32).sqrt();
        if best.is_none_or(|(quietest, _)| energy < quietest) {
            best = Some((energy, at + window / 2));
        }
        at += window;
    }
    let (quietest, cut) = best?;
    let cut = cut - cut % channels;
    if available >= max || quietest < PAUSE_LEVEL {
        Some(cut)
    } else {
        None
    }
}

struct Active {
    stop: Sender<()>,
    join: JoinHandle<Result<(), String>>,
    /// Shared with the capture thread so a live pass can read the audio so far
    /// without stopping the microphone.
    samples: Arc<Mutex<Vec<f32>>>,
    channels: usize,
    rate: u32,
}

/// A one-pole envelope follower with separate attack and release.
#[derive(Clone, Copy)]
struct Envelope {
    value: f32,
    attack: f32,
    release: f32,
}

impl Envelope {
    fn new(rate: f32, attack_seconds: f32, release_seconds: f32) -> Self {
        Self {
            value: 0.0,
            attack: coefficient(rate, attack_seconds),
            release: coefficient(rate, release_seconds),
        }
    }

    /// One sample closer to [target], quickly while rising and slowly while
    /// falling. Returns the new value.
    fn push(&mut self, target: f32) -> f32 {
        let step = if target > self.value {
            self.attack
        } else {
            self.release
        };
        self.value += (target - self.value) * step;
        self.value
    }
}

/// The one-pole step for a time constant at this sample rate: the fraction of
/// the remaining distance covered by one sample.
fn coefficient(rate: f32, seconds: f32) -> f32 {
    if rate <= 0.0 || seconds <= 0.0 {
        return 1.0;
    }
    1.0 - (-1.0 / (seconds * rate)).exp()
}

/// One second-order band-pass (RBJ cookbook, 0 dB peak gain), run per sample.
///
/// A filter bank rather than an FFT: five bands are five biquads, which cost a
/// few dozen multiplies per sample and respond on the sample that caused them,
/// where a windowed transform would impose a frame of latency on a meter whose
/// whole job is to look instant.
#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    fn band_pass(centre: f32, rate: f32, q: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * (centre / rate).clamp(1e-4, 0.45);
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: alpha / a0,
            b1: 0.0,
            b2: -alpha / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            ..Self::default()
        }
    }

    fn push(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// The live meter over one capture.
///
/// The samples are the source of truth and this state is folded forward from
/// them as frames are asked for, so the audio callback does no extra work and
/// never takes another lock. Every sample goes through one power envelope (the
/// level) and five band-pass envelopes (the shape), and a frame is a reading of
/// those, not an average over a window: an average over seconds cannot move at
/// the speed a person speaks.
struct Meter {
    /// Interleaved sample index already folded in.
    cursor: usize,
    channels: usize,
    rate: f32,
    /// Squared amplitude, smoothed, square-rooted when read: an RMS envelope
    /// rather than an average of magnitudes.
    power: Envelope,
    bands: [Envelope; 5],
    filters: [Biquad; 5],
    /// Meter frames of hold left on [LevelFrame::is_speaking].
    speaking: u32,
    /// The last [FLOOR_FRAMES] broadband levels in dBFS, and where the next one
    /// goes: the floor is the minimum of these, so it follows the room without
    /// ever being dragged up by a voice that is only passing through.
    recent: [f32; FLOOR_FRAMES],
    recent_at: usize,
    /// How many frames have actually been recorded into [Meter::recent]. A
    /// capture reads the room from what it has heard, never from the seed values
    /// in the rest of the ring: a loud room must read 0 on its first frame, not
    /// a tall bar that waits a second and a half for the window to fill.
    recent_len: usize,
    /// The floor each band is measured against. Bands are narrower than the full
    /// signal and noisier, so each one tracks its own room.
    band_floors: [f32; 5],
    /// Interleaved sample index at the last frame, so the floor's window is
    /// measured in real seconds rather than in frames.
    framed_at: usize,
    /// Decimated mono history for the pitch estimate, and the decimation phase
    /// that fills it. The ring holds the newest [PITCH_WINDOW] samples.
    pitch_phase: f32,
    history: [f32; PITCH_WINDOW],
    history_at: usize,
    pitch: f32,
    /// Frames of hold left on the pitch track, so a consonant between two vowels
    /// keeps the intonation instead of blanking it.
    voiced: u32,
}

impl Default for Meter {
    fn default() -> Self {
        Self::new(48_000.0, 1)
    }
}

impl Meter {
    fn new(rate: f32, channels: usize) -> Self {
        let rate = rate.max(1.0);
        let channels = channels.max(1);
        Self {
            cursor: 0,
            channels,
            rate,
            power: Envelope::new(rate, ATTACK_SECONDS, RELEASE_SECONDS),
            bands: std::array::from_fn(|_| {
                Envelope::new(rate, BAND_ATTACK_SECONDS, BAND_RELEASE_SECONDS)
            }),
            filters: std::array::from_fn(|band| {
                Biquad::band_pass(BAND_CENTRES[band], rate, BAND_Q)
            }),
            speaking: 0,
            recent: [FLOOR_START_DB; FLOOR_FRAMES],
            recent_at: 0,
            recent_len: 0,
            band_floors: [FLOOR_START_DB; 5],
            framed_at: 0,
            pitch_phase: 0.0,
            history: [0.0; PITCH_WINDOW],
            history_at: 0,
            pitch: 0.0,
            voiced: 0,
        }
    }

    /// Fold the interleaved samples in `samples[from..to]` into the envelopes.
    ///
    /// Frames are averaged to mono first: a meter should show what the person
    /// said, and a two-channel input says it twice.
    fn fold(&mut self, samples: &[f32], from: usize, to: usize) {
        let to = to.min(samples.len());
        let mut index = from.min(to);
        while index < to {
            let end = (index + self.channels).min(to);
            let mono = samples[index..end].iter().sum::<f32>() / self.channels as f32;
            let mono = mono.clamp(-1.0, 1.0);
            self.power.push(mono * mono);
            self.push_pitch_sample(mono);
            for (filter, band) in self.filters.iter_mut().zip(self.bands.iter_mut()) {
                let filtered = filter.push(mono);
                band.push(filtered.abs());
            }
            index = end;
        }
        self.cursor = to;
    }

    /// Add one sample to the pitch window: a signal decimated to [PITCH_RATE] by
    /// a phase accumulator, so any device rate lands on the same analysis rate.
    fn push_pitch_sample(&mut self, mono: f32) {
        self.pitch_phase += PITCH_RATE;
        if self.pitch_phase < self.rate {
            return;
        }
        self.pitch_phase -= self.rate;
        self.history[self.history_at] = mono;
        self.history_at = (self.history_at + 1) % PITCH_WINDOW;
    }

    /// The current reading, and one step of the speaking hold.
    ///
    /// Everything here is measured against this Mac's own room: the level is how
    /// far the frame stands above the quietest frame of the last 1.5 s, and each
    /// band is how far it stands above its own floor. A room that never moves —
    /// the fan, the hiss, the mains hum — is the floor itself and reads 0, so the
    /// pill never draws the room it is listening in.
    fn frame(&mut self) -> LevelFrame {
        let elapsed = self.frame_seconds();
        let amplitude = self.power.value.max(0.0).sqrt();
        let db = decibels(amplitude);
        let floor = self.noise_floor(db, elapsed);
        let level = if self.noise_only(db) {
            0.0
        } else {
            level_above_floor(db, floor)
        };

        let measured: [f32; 5] =
            std::array::from_fn(|band| decibels(self.bands[band].value.max(1e-7)));
        let band_floors = &mut self.band_floors;
        let floors: [f32; 5] = std::array::from_fn(|band| {
            track_floor(&mut band_floors[band], measured[band], elapsed)
        });
        let snr: [f32; 5] = std::array::from_fn(|band| measured[band] - floors[band]);
        let peak = snr.iter().copied().fold(f32::MIN, f32::max);
        let bands = if level <= 0.0 || peak < BAND_GATE_DB {
            // Nothing is being said, so no band is lit: the shape is a reading of
            // a voice, never of the room that voice is in.
            [0.0; 5]
        } else {
            // Each band's distance below this frame's loudest one, over the
            // shape window: the quietest band still visible is 36 dB down, and a
            // band that has not cleared its own floor is not part of the shape
            // at all.
            std::array::from_fn(|band| {
                if snr[band] < BAND_GATE_DB {
                    return 0.0;
                }
                ((snr[band] - (peak - BAND_SHAPE_DB)) / BAND_SHAPE_DB).clamp(0.0, 1.0)
            })
        };

        let pitch = self.estimate_pitch(level, elapsed);
        if level > SPEAKING_LEVEL {
            self.speaking = SPEAKING_HOLD_FRAMES;
        } else {
            self.speaking = self.speaking.saturating_sub(1);
        }
        LevelFrame {
            rms: level,
            bands,
            is_speaking: self.speaking > 0,
            pitch,
        }
    }

    /// Seconds of audio folded in since the last frame, so the floor's window and
    /// the pitch track move in real time and not in render frames.
    fn frame_seconds(&mut self) -> f32 {
        let elapsed =
            self.cursor.saturating_sub(self.framed_at) as f32 / (self.rate * self.channels as f32);
        self.framed_at = self.cursor;
        elapsed
    }

    /// The room's level now: the quietest frame of the last 1.5 s plus the bias,
    /// in dBFS. A voice cannot raise it, because it does not own the minimum, and
    /// a fan that switches on becomes the new floor within one window.
    fn noise_floor(&mut self, db: f32, elapsed: f32) -> f32 {
        if elapsed > 0.0 {
            self.recent[self.recent_at] = db;
            self.recent_at = (self.recent_at + 1) % FLOOR_FRAMES;
            self.recent_len = (self.recent_len + 1).min(FLOOR_FRAMES);
        }
        match self.recent_stats() {
            Some((quietest, _)) => (quietest + FLOOR_BIAS_DB).clamp(FLOOR_MIN_DB, FLOOR_MAX_DB),
            // Nothing has been heard yet, so there is no floor to measure against.
            None => FLOOR_START_DB,
        }
    }

    /// The quietest and loudest frame of the window, over the frames that have
    /// actually arrived.
    fn recent_stats(&self) -> Option<(f32, f32)> {
        let heard = if self.recent_len < FLOOR_FRAMES {
            &self.recent[..self.recent_len]
        } else {
            &self.recent[..]
        };
        heard.iter().fold(None, |stats: Option<(f32, f32)>, value| {
            Some(match stats {
                None => (*value, *value),
                Some((quietest, loudest)) => (quietest.min(*value), loudest.max(*value)),
            })
        })
    }

    /// True when this frame is the room and not a voice: the window has not moved
    /// and the frame sits on the window's own floor. Steady noise is the one
    /// thing a level gate alone cannot separate from a held vowel, because a
    /// vowel is loud and a fan is loud too.
    fn noise_only(&self, db: f32) -> bool {
        match self.recent_stats() {
            Some((quietest, loudest)) => {
                loudest - quietest < NOISE_DYNAMICS_DB && db - quietest < NOISE_BAND_DB
            }
            // A capture that has not heard anything yet is not a voice.
            None => true,
        }
    }

    /// The voice's fundamental, or 0 when the window is unvoiced or too quiet to
    /// measure. Held for a few frames across consonants, smoothed across
    /// syllables, and protected against octave jumps — the estimator's usual
    /// failure, which would otherwise flash the colour an octave out.
    fn estimate_pitch(&mut self, level: f32, elapsed: f32) -> f32 {
        if elapsed <= 0.0 {
            return self.pitch;
        }
        let measured = if level > 0.0 {
            self.autocorrelate_pitch()
        } else {
            0.0
        };
        if measured > 0.0 {
            self.voiced = PITCH_HOLD_FRAMES;
            let step = 1.0 - (-elapsed / PITCH_SMOOTH_SECONDS).exp();
            self.pitch = if self.pitch <= 0.0 {
                measured
            } else {
                let ratio = measured / self.pitch;
                if (ratio - 2.0).abs() < 0.2 || (ratio - 0.5).abs() < 0.06 {
                    self.pitch
                } else {
                    self.pitch + (measured - self.pitch) * step
                }
            };
        } else if self.voiced > 0 {
            self.voiced -= 1;
        } else {
            self.pitch = 0.0;
        }
        self.pitch
    }

    /// The fundamental of the last [PITCH_WINDOW] decimated samples, or 0 when
    /// nothing in it is periodic enough to call a pitch.
    ///
    /// Normalised autocorrelation over the lags that cover
    /// [PITCH_MIN_HZ]..[PITCH_MAX_HZ], refined by a parabola through the winning
    /// lag and its neighbours: at 8 kHz one lag is 40 Hz at the top of the range,
    /// which is coarser than a voice moves.
    fn autocorrelate_pitch(&self) -> f32 {
        let oldest = self.history_at;
        let sample = |index: usize| self.history[(oldest + index) % PITCH_WINDOW];
        let min_lag = (PITCH_RATE / PITCH_MAX_HZ) as usize;
        let max_lag = (PITCH_RATE / PITCH_MIN_HZ) as usize;
        let window = PITCH_WINDOW.saturating_sub(max_lag);
        if window < min_lag * 2 {
            return 0.0;
        }

        let mut scores = [0.0f32; 128];
        let mut best_lag = min_lag;
        for lag in min_lag..=max_lag {
            scores[lag] = correlation(&sample, lag, window);
            if scores[lag] > scores[best_lag] {
                best_lag = lag;
            }
        }
        if scores[best_lag] < PITCH_VOICING {
            return 0.0;
        }

        // A periodic window correlates just as well at two periods as at one, so
        // the global maximum can be a subharmonic: take the first lag that is
        // within a tenth of the best and is a peak of its own. That is the
        // fundamental, and it keeps a voice an octave from dropping out of the
        // track when one of its harmonics is stronger than the fundamental.
        let floor = (scores[best_lag] * 0.9).max(PITCH_VOICING);
        let mut chosen = best_lag;
        for lag in min_lag..=max_lag {
            if scores[lag] >= floor && scores[lag] >= scores[(lag + 1).min(max_lag)] {
                chosen = lag;
                break;
            }
        }

        let mut lag = chosen as f32;
        if chosen > min_lag && chosen < max_lag {
            let previous = scores[chosen - 1];
            let next = scores[chosen + 1];
            let curvature = previous - 2.0 * scores[chosen] + next;
            if curvature < -1e-6 {
                let delta = 0.5 * (previous - next) / curvature;
                // A flat peak — a pure tone, where every lag near it is equally
                // good — would otherwise be extrapolated into nonsense.
                if delta.abs() < 0.5 {
                    lag += delta;
                }
            }
        }
        (PITCH_RATE / lag.clamp(1.0, PITCH_WINDOW as f32)).clamp(PITCH_MIN_HZ, PITCH_MAX_HZ)
    }
}

/// A linear amplitude in dBFS.
fn decibels(amplitude: f32) -> f32 {
    20.0 * amplitude.max(1e-7).log10()
}

/// How far a frame stands above the room, as a display level: 0 at the gate, and
/// approached but never reached at the top of the scale.
///
/// The mapping is in decibels because loudness is: a linear scale would spend
/// most of a bar's height on levels nobody speaks at, and the first quiet word
/// would be indistinguishable from silence. The exponential knee is what keeps a
/// shout from flattening the row — a hard clamp would hold every loud syllable at
/// exactly full scale — while still leaving a whisper room to move.
fn level_above_floor(db: f32, floor_db: f32) -> f32 {
    let above = db - floor_db - GATE_DB;
    if above <= 0.0 {
        0.0
    } else {
        1.0 - (-above / SPAN_DB).exp()
    }
}

/// Move one band's floor toward what its own part of the spectrum is doing.
///
/// Down immediately, so a notch that quiets down stops lighting its band, and up
/// no faster than [FLOOR_RISE_DB] a second, so a voice passing through cannot
/// become the floor it is measured against.
fn track_floor(floor: &mut f32, db: f32, elapsed: f32) -> f32 {
    if elapsed > 0.0 {
        if db < *floor {
            let step = 1.0 - (-elapsed / FLOOR_FALL_SECONDS).exp();
            *floor += (db - *floor) * step;
        } else {
            *floor = (*floor + FLOOR_RISE_DB * elapsed).min(db - FLOOR_MARGIN_DB);
        }
        *floor = floor.clamp(FLOOR_MIN_DB, FLOOR_MAX_DB);
    }
    *floor
}

/// The normalised correlation of the window against itself at [lag]: 1 for a
/// perfectly periodic window, near 0 for noise. Normalising by both windows'
/// energy is what keeps a loud harmonic from winning on amplitude alone.
fn correlation(sample: &impl Fn(usize) -> f32, lag: usize, window: usize) -> f32 {
    let mut near = 0.0f32;
    let mut far = 0.0f32;
    let mut product = 0.0f32;
    for index in 0..window {
        let a = sample(index);
        let b = sample(index + lag);
        product += a * b;
        near += a * a;
        far += b * b;
    }
    let energy = (near * far).sqrt();
    if energy < 1e-9 {
        0.0
    } else {
        product / energy
    }
}

/// A capture whose stream is closed but whose samples are still held.
///
/// The microphone is released the moment the person stops talking — a device
/// should not stay open while a double-press window runs down — and the take it
/// produced stays here, in the same buffer, so a press inside that window can
/// reopen the stream onto it and continue one dictation rather than two.
struct Paused {
    samples: Arc<Mutex<Vec<f32>>>,
    channels: usize,
    rate: u32,
}

/// One capture at a time. `start` fails rather than silently stacking streams.
#[derive(Default)]
pub struct LocalRecorder {
    active: Mutex<Option<Active>>,
    /// The take of a turn that has released the microphone but not finished.
    paused: Mutex<Option<Paused>>,
    /// Sample offset of the next unfinished chunk boundary. Reset per recording.
    next_chunk_at: Mutex<usize>,
    /// The live meter, folded forward from the active capture's samples.
    meter: Mutex<Meter>,
}

impl LocalRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens the default input device and starts collecting samples. Returns
    /// only once the stream is actually playing, so a refused permission is a
    /// start error rather than an empty transcript later.
    ///
    /// Only one capture is ever live: a start that arrives while the previous
    /// capture is still winding down (a stop that was in flight when a new turn
    /// began) destroys the old stream and takes over, instead of refusing. The
    /// old instance is stopped and joined before the new one opens, so the
    /// microphone never holds two streams and the new turn is the focused one.
    pub fn start(&self) -> Result<(), String> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(previous) = active.take() {
            let _ = previous.stop.send(());
            let _ = previous.join.join();
        }
        let (stop_tx, stop_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let samples: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&samples);
        let join = thread::spawn(move || capture(stop_rx, ready_tx, shared));
        match ready_rx.recv_timeout(Duration::from_secs(6)) {
            Ok(Ok((channels, rate))) => {
                *self
                    .next_chunk_at
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = 0;
                // A new turn holds no take from the last one.
                *self
                    .paused
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = None;
                // A new capture starts a new meter: coefficients belong to the
                // device's sample rate, and a filter holding the last take's
                // tail would open this one with a flash of old audio.
                *self.meter.lock().unwrap_or_else(|error| error.into_inner()) =
                    Meter::new(rate as f32, channels);
                *active = Some(Active {
                    stop: stop_tx,
                    join,
                    samples,
                    channels,
                    rate,
                });
                Ok(())
            }
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                // The capture thread is stuck inside CoreAudio, which is where a
                // microphone permission prompt that nobody has answered leaves
                // it. Joining it would stick this call to it for good, and the
                // turn would sit on "Listening" with no word of why: it is told
                // to stop and left behind, and the person is told what to check.
                let _ = stop_tx.send(());
                drop(join);
                Err(
                    "The microphone did not start. Check the OS microphone permission for this app."
                        .into(),
                )
            }
        }
    }

    /// Stops capture and returns a 16 kHz mono 16-bit WAV.
    ///
    /// A paused take finishes here too: the stream is already closed, so this
    /// only reads what it captured.
    pub fn stop(&self) -> Result<Vec<u8>, String> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        match active {
            Some(active) => {
                let _ = active.stop.send(());
                match active.join.join() {
                    Ok(Ok(())) => finalise(&active.samples, active.channels, active.rate),
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err("The microphone thread stopped unexpectedly.".into()),
                }
            }
            None => {
                let paused = self
                    .paused
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .take();
                match paused {
                    Some(paused) => finalise(&paused.samples, paused.channels, paused.rate),
                    None => {
                        Err("Nothing was recording — press the key to start a dictation.".into())
                    }
                }
            }
        }
    }

    /// Close the microphone and hold the take.
    ///
    /// Called the moment a hold-to-talk key comes up, so the device is free
    /// during the double-press window instead of recording through it. Returns
    /// whether there was a capture to pause.
    pub fn pause(&self) -> bool {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        match active {
            Some(active) => {
                let _ = active.stop.send(());
                let _ = active.join.join();
                *self
                    .paused
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(Paused {
                    samples: active.samples,
                    channels: active.channels,
                    rate: active.rate,
                });
                true
            }
            None => false,
        }
    }

    /// Reopen the microphone onto the paused take, appending to its samples.
    ///
    /// This is the double press: the same dictation continues, and the words
    /// already captured are still in its buffer. The device's format is the one
    /// the take was cut in, not whatever the input device reports now.
    pub fn resume(&self) -> Result<(), String> {
        let paused = self
            .paused
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let Some(paused) = paused else {
            return Err("There was no paused recording to continue.".into());
        };
        let (stop_tx, stop_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let shared = Arc::clone(&paused.samples);
        let join = thread::spawn(move || capture(stop_rx, ready_tx, shared));
        match ready_rx.recv_timeout(Duration::from_secs(6)) {
            Ok(Ok(_)) => {
                *self
                    .active
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(Active {
                    stop: stop_tx,
                    join,
                    samples: paused.samples,
                    channels: paused.channels,
                    rate: paused.rate,
                });
                Ok(())
            }
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                let _ = stop_tx.send(());
                let _ = join.join();
                Err(
                    "The microphone did not start. Check the OS microphone permission for this app."
                        .into(),
                )
            }
        }
    }

    /// Whether a turn has released the microphone but not finished.
    pub fn is_paused(&self) -> bool {
        self.paused
            .lock()
            .map(|paused| paused.is_some())
            .unwrap_or(false)
    }

    /// The paused take as a WAV, without consuming it: what a release can
    /// transcribe while it waits to see whether the turn is really over.
    ///
    /// A take too short to be speech is not offered here, so the early path
    /// stays silent about it and the stop that follows reports the length — one
    /// honest sentence about a tap, not a transcription of a tenth of a second.
    pub fn paused_wav(&self) -> Option<Vec<u8>> {
        let paused = self.paused.lock().ok()?;
        let paused = paused.as_ref()?;
        finalise(&paused.samples, paused.channels, paused.rate).ok()
    }

    /// Take the next realtime phrase, cut at a pause (see [`phrase_cut`]), as a
    /// 16 kHz mono WAV, and move the boundary past it. `None` until a phrase is
    /// ready.
    pub fn take_phrase(&self) -> Option<Vec<u8>> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let active = active.as_ref()?;
        let samples = active
            .samples
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut boundary = self
            .next_chunk_at
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let cut = phrase_cut(
            &samples,
            active.channels,
            active.rate,
            *boundary,
            PHRASE_MIN_SECONDS,
            PHRASE_MAX_SECONDS,
        )?;
        let wav = wav_16k_mono(&samples[*boundary..cut], active.channels, active.rate);
        *boundary = cut;
        Some(wav)
    }

    /// The audio after the last phrase boundary, live or paused, as a 16 kHz
    /// mono WAV. `None` when less than a fifth of a second is left: there is
    /// nothing in it worth a transcription.
    pub fn tail_wav(&self) -> Option<Vec<u8>> {
        let from = *self
            .next_chunk_at
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let slice = |samples: &Arc<Mutex<Vec<f32>>>, channels: usize, rate: u32| {
            let samples = samples.lock().unwrap_or_else(|error| error.into_inner());
            let from = from.min(samples.len());
            (samples.len() - from >= (rate as usize / 5) * channels)
                .then(|| wav_16k_mono(&samples[from..], channels, rate))
        };
        if let Some(active) = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            return slice(&active.samples, active.channels, active.rate);
        }
        let paused = self
            .paused
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let paused = paused.as_ref()?;
        slice(&paused.samples, paused.channels, paused.rate)
    }

    /// Read the take so far, live or paused, without copying it: [read] gets
    /// the interleaved samples, the channel count and the device rate, under
    /// the capture's own lock. Keep it short; the microphone thread writes
    /// through the same lock.
    pub fn with_take<R>(&self, read: impl FnOnce(&[f32], usize, u32) -> R) -> Option<R> {
        let view = |samples: &Arc<Mutex<Vec<f32>>>, channels: usize, rate: u32| {
            let samples = samples.lock().unwrap_or_else(|error| error.into_inner());
            read(&samples, channels.max(1), rate)
        };
        if let Some(active) = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
        {
            return Some(view(&active.samples, active.channels, active.rate));
        }
        let paused = self
            .paused
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let paused = paused.as_ref()?;
        Some(view(&paused.samples, paused.channels, paused.rate))
    }

    /// Give up on the current capture: close the stream and drop the samples.
    pub fn discard(&self) {
        if let Some(active) = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = active.stop.send(());
            let _ = active.join.join();
        }
        *self
            .paused
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }

    /// The audio captured so far, as a 16 kHz mono WAV of the last [seconds].
    ///
    /// Live partials read this while the microphone is still open: the
    /// committed transcript is taken from [`LocalRecorder::stop`] instead, so a
    /// partial can never be pasted.
    pub fn snapshot(&self, seconds: u32) -> Option<Vec<u8>> {
        let active = self.active.lock().ok()?;
        let active = active.as_ref()?;
        let samples = active
            .samples
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let window = (active.rate as usize)
            .saturating_mul(seconds as usize)
            .max(1)
            .saturating_mul(active.channels);
        let start = samples.len().saturating_sub(window);
        Some(wav_16k_mono(
            &samples[start..],
            active.channels,
            active.rate,
        ))
    }

    /// The pill's meter frame now, from the samples this recorder owns.
    ///
    /// The pill's waveform is motion, and a motion source has to exist: the
    /// frames a dictation client takes from a desktop come over the event
    /// socket, and a desktop that is not running its own voice session while
    /// an extension owns the microphone pushes flat levels — the wave then
    /// reads as a still image no matter how loud the person is. The samples
    /// this recorder holds are the same ones the transcript is cut from, so
    /// the pill meters what was actually said rather than what the desktop
    /// remembered.
    ///
    /// [seconds] bounds the catch-up, not the frame: only the newest audio a
    /// stalled reader missed is folded in, and the envelopes already carry
    /// everything before it.
    pub fn meter(&self, seconds: u32) -> Option<LevelFrame> {
        let held = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let active = held.as_ref()?;
        let channels = active.channels.max(1);
        let mut meter = self.meter.lock().unwrap_or_else(|error| error.into_inner());
        if meter.channels != channels || (meter.rate - active.rate as f32).abs() > 1.0 {
            *meter = Meter::new(active.rate as f32, channels);
        }
        let samples = active.samples.lock().ok()?;
        let backlog = (active.rate as usize)
            .saturating_mul(seconds.max(1) as usize)
            .saturating_mul(channels);
        let to = samples.len();
        let from = meter.cursor.max(to.saturating_sub(backlog));
        meter.fold(&samples, from, to);
        Some(meter.frame())
    }

    /// How many samples have arrived: the caller uses the delta to decide
    /// whether a live pass would have new audio to decode.
    pub fn frames(&self) -> usize {
        self.active
            .lock()
            .ok()
            .and_then(|active| {
                active
                    .as_ref()
                    .and_then(|active| active.samples.lock().ok().map(|samples| samples.len()))
            })
            .unwrap_or(0)
    }

    /// The audio captured since device-sample offset [from], as raw 16 kHz mono
    /// little-endian PCM16 with no header, and the offset to pass next time.
    ///
    /// This is what feeds the desktop's streaming route: each call carries only
    /// what is new, so a long take costs the same per second at the end as at
    /// the start. `None` when less than a tenth of a second has arrived.
    pub fn pcm_since(&self, from: usize) -> Option<(Vec<u8>, usize)> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let active = active.as_ref()?;
        let channels = active.channels.max(1);
        let samples = active
            .samples
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let end = samples.len() - samples.len() % channels;
        let from = from.min(end);
        if end - from < (active.rate as usize / 10) * channels {
            return None;
        }
        let wav = wav_16k_mono(&samples[from..end], channels, active.rate);
        Some((wav[44..].to_vec(), end))
    }

    /// Take the next finished chunk of the current recording, as a 16 kHz mono
    /// WAV, and advance the boundary past it.
    ///
    /// Chunks are cut on fixed boundaries from the start of the take, so a long
    /// dictation is answered in pieces (`take_chunk` → transcribe → keep) rather
    /// than as one finished-file request that outlives the desktop. Returns
    /// `None` until a full chunk has been captured; the caller waits and tries
    /// again.
    pub fn take_chunk(&self, seconds: u32) -> Option<Vec<u8>> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let active = active.as_mut()?;
        let channels = active.channels.max(1);
        let chunk_samples = (active.rate as usize) * (seconds as usize).max(1) * channels;
        let next = *self
            .next_chunk_at
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let end = next + chunk_samples;
        if end
            > active
                .samples
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .len()
        {
            return None;
        }
        let samples = active
            .samples
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let wav = wav_16k_mono(&samples[next..end], channels, active.rate);
        *self
            .next_chunk_at
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = end;
        Some(wav)
    }
}

/// A held take as the finished WAV, with the length check every stop makes.
fn finalise(samples: &Arc<Mutex<Vec<f32>>>, channels: usize, rate: u32) -> Result<Vec<u8>, String> {
    let samples = samples
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    if samples.len() < (rate as usize / 5) * channels {
        return Err("That was shorter than 0.2 s — hold the key while you speak.".into());
    }
    Ok(wav_16k_mono(&samples, channels, rate))
}

/// The name of the input device a capture would open now.
pub fn input_device_name() -> String {
    cpal::default_host()
        .default_input_device()
        .and_then(|device| device.name().ok())
        .unwrap_or_else(|| "the default microphone".to_string())
}

fn capture(
    stop: Receiver<()>,
    ready: Sender<Result<(usize, u32), String>>,
    samples: Arc<Mutex<Vec<f32>>>,
) -> Result<(), String> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "This machine has no default input device.".to_string())?;
    let supported = device
        .default_input_config()
        .map_err(|error| format!("The input device has no usable configuration: {error}"))?;
    let format = supported.sample_format();
    let channels = supported.channels() as usize;
    let rate = supported.sample_rate().0;
    let config: cpal::StreamConfig = supported.into();

    let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let error_sink = Arc::clone(&failure);

    let stream = match format {
        cpal::SampleFormat::F32 => {
            let sink = Arc::clone(&samples);
            device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    if let Ok(mut out) = sink.lock() {
                        out.extend_from_slice(data);
                    }
                },
                move |error| {
                    if let Ok(mut slot) = error_sink.lock() {
                        *slot = Some(error.to_string());
                    }
                },
                None,
            )
        }
        cpal::SampleFormat::I16 => {
            let sink = Arc::clone(&samples);
            let error_sink = Arc::clone(&failure);
            device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    if let Ok(mut out) = sink.lock() {
                        out.extend(data.iter().map(|value| *value as f32 / 32768.0));
                    }
                },
                move |error| {
                    if let Ok(mut slot) = error_sink.lock() {
                        *slot = Some(error.to_string());
                    }
                },
                None,
            )
        }
        cpal::SampleFormat::U16 => {
            let sink = Arc::clone(&samples);
            let error_sink = Arc::clone(&failure);
            device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    if let Ok(mut out) = sink.lock() {
                        out.extend(data.iter().map(|value| (*value as f32 - 32768.0) / 32768.0));
                    }
                },
                move |error| {
                    if let Ok(mut slot) = error_sink.lock() {
                        *slot = Some(error.to_string());
                    }
                },
                None,
            )
        }
        other => {
            let _ = ready.send(Err(format!(
                "The input device uses unsupported sample format {other:?}."
            )));
            return Err("The microphone's sample format is not supported.".into());
        }
    }
    .map_err(|error| format!("The microphone stream could not be opened: {error}"))?;

    if let Err(error) = stream.play() {
        let _ = ready.send(Err(format!("The microphone could not start: {error}")));
        return Err(format!("The microphone could not start: {error}"));
    }
    let _ = ready.send(Ok((channels, rate)));
    let _ = stop.recv();
    drop(stream);

    if let Some(error) = failure
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        return Err(format!("The microphone stream failed: {error}"));
    }
    Ok(())
}

pub fn wav_16k_mono(samples: &[f32], channels: usize, rate: u32) -> Vec<u8> {
    let mono: Vec<f32> = if channels <= 1 {
        samples.to_vec()
    } else {
        samples
            .chunks(channels)
            .map(|frame| frame.iter().copied().sum::<f32>() / channels as f32)
            .collect()
    };
    let resampled = if rate == TARGET_RATE {
        mono
    } else {
        let length = mono.len() * TARGET_RATE as usize / rate.max(1) as usize;
        (0..length)
            .map(|index| {
                let position = index as f64 * rate as f64 / TARGET_RATE as f64;
                let left = position.floor() as usize;
                let right = (left + 1).min(mono.len().saturating_sub(1));
                let blend = (position - left as f64) as f32;
                mono.get(left).copied().unwrap_or(0.0) * (1.0 - blend)
                    + mono.get(right).copied().unwrap_or(0.0) * blend
            })
            .collect()
    };

    let data_len = (resampled.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&TARGET_RATE.to_le_bytes());
    wav.extend_from_slice(&(TARGET_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in resampled {
        let value = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        wav.extend_from_slice(&value.to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speech(seconds: f32, rate: u32, level: f32) -> Vec<f32> {
        (0..(seconds * rate as f32) as usize)
            .map(|i| level * ((i as f32) * 0.07).sin())
            .collect()
    }

    #[test]
    fn a_phrase_waits_for_a_pause_and_cuts_inside_it() {
        let rate = 16_000;
        let mut take = speech(3.0, rate, 0.3);
        assert_eq!(
            phrase_cut(&take, 1, rate, 0, 2.5, 7.5),
            None,
            "still talking"
        );
        let pause_at = take.len();
        take.extend(std::iter::repeat_n(0.0, rate as usize / 4));
        take.extend(speech(1.0, rate, 0.3));
        let cut = phrase_cut(&take, 1, rate, 0, 2.5, 7.5).expect("a pause is a cut");
        assert!(cut >= pause_at && cut <= pause_at + rate as usize / 4);
    }

    #[test]
    fn a_speaker_who_never_pauses_is_cut_at_the_ceiling() {
        let rate = 16_000;
        let take = speech(8.0, rate, 0.3);
        let cut = phrase_cut(&take, 1, rate, 0, 2.5, 7.5).expect("the ceiling cuts");
        assert!(cut <= (7.5 * rate as f32) as usize);
        assert!(cut >= (2.5 * rate as f32) as usize);
    }

    #[test]
    fn a_stereo_cut_lands_on_a_frame() {
        let rate = 16_000;
        let mut take = speech(3.0, rate, 0.3);
        take.extend(std::iter::repeat_n(0.0, rate as usize));
        let cut = phrase_cut(&take, 2, rate / 2, 0, 1.0, 7.5).unwrap();
        assert_eq!(cut % 2, 0);
    }

    /// A pure tone at [hz] for [seconds], which is what a voice is not, but a
    /// voice has a pitch and this is the only shape whose band an assertion can
    /// name.
    fn tone(rate: f32, hz: f32, amplitude: f32, seconds: f32) -> Vec<f32> {
        let count = (rate * seconds) as usize;
        (0..count)
            .map(|step| amplitude * (2.0 * std::f32::consts::PI * hz * step as f32 / rate).sin())
            .collect()
    }

    #[test]
    fn pausing_nothing_is_a_no_op_rather_than_a_claim() {
        // Every one of these is a state the machine reaches on a stray press or
        // a turn that never opened the microphone, and none may panic or pretend
        // there is audio: the double-press path asks all of them.
        let recorder = LocalRecorder::new();
        assert!(!recorder.pause());
        assert!(!recorder.is_paused());
        assert!(recorder.paused_wav().is_none());
        assert!(recorder.resume().is_err());
        assert!(recorder.stop().is_err());
        recorder.discard();
        assert!(!recorder.is_paused());
    }

    #[test]
    fn silence_reads_as_silence() {
        let mut meter = Meter::new(48_000.0, 1);
        let quiet = vec![0.0f32; 4_800];
        meter.fold(&quiet, 0, quiet.len());
        let frame = meter.frame();
        assert_eq!(frame.rms, 0.0);
        assert!(frame.bands.iter().all(|band| *band == 0.0));
        assert!(!frame.is_speaking);
    }

    #[test]
    fn a_tone_lights_the_band_that_holds_it() {
        let mut meter = Meter::new(48_000.0, 1);
        // A capture always opens on the room before anyone speaks; the meter
        // needs that much to know what silence is, and this is it.
        let quiet = vec![0.0f32; 4_800];
        meter.fold(&quiet, 0, quiet.len());
        assert_eq!(meter.frame().rms, 0.0);
        let samples = tone(48_000.0, 1_000.0, 0.4, 0.25);
        meter.fold(&samples, 0, samples.len());
        let frame = meter.frame();
        let peak = frame
            .bands
            .iter()
            .enumerate()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .map(|(band, _)| band)
            .unwrap();
        // 1 kHz sits between the third and the fourth centre; either may win.
        assert!(
            peak == 2 || peak == 3,
            "peak band was {peak}: {:?}",
            frame.bands
        );
        assert_eq!(frame.bands[peak], 1.0, "the loudest band fills its bar");
        assert!(
            frame.bands[0] < 0.5,
            "120 Hz should not answer a 1 kHz tone: {:?}",
            frame.bands
        );
        assert!(
            frame.bands[4] < 0.5,
            "5.5 kHz should not answer a 1 kHz tone: {:?}",
            frame.bands
        );
        assert!(frame.rms > 0.4, "the level was {} of full scale", frame.rms);
        assert!(frame.is_speaking);
    }

    #[test]
    fn the_first_twenty_ms_of_speech_already_show() {
        let mut meter = Meter::new(48_000.0, 1);
        let quiet = vec![0.0f32; 4_800];
        meter.fold(&quiet, 0, quiet.len());
        assert_eq!(meter.frame().rms, 0.0);
        let onset = tone(48_000.0, 400.0, 0.3, 0.02);
        meter.fold(&onset, 0, onset.len());
        let frame = meter.frame();
        assert!(
            frame.rms > 0.5,
            "20 ms into a syllable the level was only {}",
            frame.rms
        );
        assert!(frame.is_speaking);
    }

    #[test]
    fn the_meter_falls_slower_than_it_rises() {
        let mut meter = Meter::new(48_000.0, 1);
        let quiet = vec![0.0f32; 4_800];
        meter.fold(&quiet, 0, quiet.len());
        assert_eq!(meter.frame().rms, 0.0);
        let loud = tone(48_000.0, 400.0, 0.3, 0.3);
        meter.fold(&loud, 0, loud.len());
        let held = meter.frame().rms;

        let blink = vec![0.0f32; 4_800];
        meter.fold(&blink, 0, blink.len());
        let after_a_blink = meter.frame().rms;

        let pause = vec![0.0f32; 14_400];
        meter.fold(&pause, 0, pause.len());
        let after_a_pause = meter.frame().rms;

        assert!(after_a_blink < held, "{after_a_blink} was not under {held}");
        assert!(
            after_a_blink > 0.2,
            "100 ms of quiet dropped the bar to {after_a_blink}; the release is the shape"
        );
        assert!(
            after_a_pause < after_a_blink,
            "the meter never falls: {after_a_blink} then {after_a_pause}"
        );
    }

    #[test]
    fn a_stereo_capture_is_metered_as_mono() {
        // Both captures open on the same room, so both have a floor to subtract
        // before the tone arrives.
        let mut mono = vec![0.0f32; 4_800];
        mono.extend(tone(48_000.0, 500.0, 0.25, 0.2));
        let stereo: Vec<f32> = mono.iter().flat_map(|sample| [*sample, *sample]).collect();
        let mut one = Meter::new(48_000.0, 1);
        one.fold(&mono, 0, 4_800);
        one.fold(&mono, 4_800, mono.len());
        one.frame();
        let mut two = Meter::new(48_000.0, 2);
        two.fold(&stereo, 0, 9_600);
        two.fold(&stereo, 9_600, stereo.len());
        two.frame();
        let (mono_level, stereo_level) = (one.frame().rms, two.frame().rms);
        assert!(
            (mono_level - stereo_level).abs() < 0.02,
            "mono read {mono_level}, stereo read {stereo_level}"
        );
    }

    /// Deterministic hiss: white noise from a tiny LCG, so a test runs the same
    /// way every time and "the room" can be pinned exactly.
    fn hiss(rate: f32, amplitude: f32, seconds: f32, seed: u32) -> Vec<f32> {
        let count = (rate * seconds) as usize;
        let mut state = seed;
        (0..count)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let unit = (state >> 8) as f32 / (1u32 << 24) as f32;
                amplitude * (unit * 2.0 - 1.0)
            })
            .collect()
    }

    /// Feed [samples] through the meter the way the pill does — about sixty
    /// frames a second — so the floor's window and the pitch hold move as they
    /// would live, and return the last frame.
    fn play(samples: &[f32], meter: &mut Meter, at: &mut usize, frames: usize) -> LevelFrame {
        let step = (48_000.0 / 60.0) as usize;
        let mut frame = meter.frame();
        for _ in 0..frames {
            let next = (*at + step).min(samples.len());
            meter.fold(samples, *at, next);
            *at = next;
            frame = meter.frame();
        }
        frame
    }

    #[test]
    fn the_room_is_measured_and_never_drawn() {
        // A fan and a hiss: loud enough to move an undamped meter, and steady
        // enough that it is the room rather than a voice.
        let room = hiss(48_000.0, 0.01, 2.0, 7);
        let mut meter = Meter::new(48_000.0, 1);
        let mut at = 0;
        let frame = play(&room, &mut meter, &mut at, 120);
        assert_eq!(
            frame.rms, 0.0,
            "the room was drawn at {} of full scale",
            frame.rms
        );
        assert!(
            frame.bands.iter().all(|band| *band == 0.0),
            "a band answered the room: {:?}",
            frame.bands
        );
        assert!(!frame.is_speaking, "the room is not somebody talking");
    }

    #[test]
    fn a_loud_room_reads_zero_from_its_first_frame() {
        // A capture in a noisy room has no history to learn its floor from, and a
        // window seeded with a guess would draw the fan at full height until the
        // real frames replaced it. The first frame has to read the room it just
        // heard.
        let room = hiss(48_000.0, 0.02, 0.5, 5);
        let mut meter = Meter::new(48_000.0, 1);
        let mut at = 0;
        let frame = play(&room, &mut meter, &mut at, 1);
        assert_eq!(
            frame.rms, 0.0,
            "the first frame drew the room at {}",
            frame.rms
        );
    }

    #[test]
    fn a_voice_over_the_room_is_still_a_voice() {
        let room = hiss(48_000.0, 0.012, 3.0, 11);
        let mut meter = Meter::new(48_000.0, 1);
        let mut at = 0;
        assert_eq!(play(&room, &mut meter, &mut at, 100).rms, 0.0);

        // A syllable lands on top of the same room: it has to read as speech,
        // with its own pitch, even though the room is still there underneath.
        let mut mixed: Vec<f32> = room[at.saturating_sub(48_000)..].to_vec();
        let voice = tone(48_000.0, 180.0, 0.25, 0.35);
        for (index, sample) in voice.iter().enumerate() {
            if let Some(room) = mixed.get_mut(index) {
                *room += sample;
            } else {
                mixed.push(*sample);
            }
        }
        let mut spoken = 0;
        let frame = play(&mixed, &mut meter, &mut spoken, 21);
        assert!(
            frame.rms > 0.5,
            "a voice over its own room read {} of full scale",
            frame.rms
        );
        assert!(frame.is_speaking);
        assert!(
            frame.bands.iter().any(|band| *band > 0.8),
            "no band lit up for the voice: {:?}",
            frame.bands
        );
        assert!(
            (frame.pitch - 180.0).abs() < 10.0,
            "the voice's pitch read {} Hz",
            frame.pitch
        );
    }

    #[test]
    fn a_voice_reports_its_pitch_and_noise_reports_none() {
        for hz in [110.0, 220.0, 330.0] {
            // A capture opens on the room before the voice: one tenth of a
            // second of it is enough for a floor to measure against.
            let mut samples = vec![0.0f32; 4_800];
            samples.extend(tone(48_000.0, hz, 0.3, 0.4));
            let mut meter = Meter::new(48_000.0, 1);
            let mut at = 0;
            let frame = play(&samples, &mut meter, &mut at, 26);
            assert!(frame.rms > 0.5, "{hz} Hz did not register");
            assert!(
                (frame.pitch - hz).abs() < hz * 0.05,
                "{hz} Hz read {} Hz",
                frame.pitch
            );
        }

        // Hiss is not periodic, so it has no fundamental to report — and after a
        // window of it, it is the floor.
        let room = hiss(48_000.0, 0.02, 2.0, 3);
        let mut meter = Meter::new(48_000.0, 1);
        let mut at = 0;
        let frame = play(&room, &mut meter, &mut at, 110);
        assert_eq!(frame.pitch, 0.0, "noise claimed {} Hz", frame.pitch);
        assert_eq!(frame.rms, 0.0);
    }

    #[test]
    fn a_silence_reports_no_pitch() {
        let mut meter = Meter::new(48_000.0, 1);
        let quiet = vec![0.0f32; 9_600];
        let mut at = 0;
        let frame = play(&quiet, &mut meter, &mut at, 4);
        assert_eq!(frame.pitch, 0.0);
        assert_eq!(frame.rms, 0.0);
    }

    #[test]
    fn folding_no_new_audio_leaves_the_reading_alone() {
        let mut samples = vec![0.0f32; 4_800];
        samples.extend(tone(48_000.0, 300.0, 0.4, 0.2));
        let mut meter = Meter::new(48_000.0, 1);
        meter.fold(&samples, 0, 4_800);
        assert_eq!(meter.frame().rms, 0.0);
        meter.fold(&samples, 4_800, samples.len());
        let first = meter.frame().rms;
        meter.fold(&samples, samples.len(), samples.len());
        let second = meter.frame().rms;
        assert_eq!(first, second);
    }
}
