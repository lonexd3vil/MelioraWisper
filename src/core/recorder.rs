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

/// Display windows in dBFS: the floor is 0 and the ceiling is 1. Full scale is
/// -3 dBFS because a microphone that reaches it is already clipping; a band's
/// magnitude sits below the full-band level by construction, so its window
/// starts lower.
const LEVEL_FLOOR_DB: f32 = -55.0;
const LEVEL_CEIL_DB: f32 = -3.0;

/// How narrow one band is. A quarter of an octave: wide enough that a voice
/// never falls between two bars, narrow enough that neighbouring bars are not
/// copies of one another.
const BAND_Q: f32 = 4.0;

/// A band below -62 dBFS is silence, and every band within 36 dB of the loudest
/// one gets a bar: the shape is relative to the frame's own peak, because an
/// absolute window pins every loud band at full scale and the row reads flat
/// exactly when someone is speaking. The absolute loudness is [LevelFrame::rms].
const BAND_FLOOR_DB: f32 = -62.0;
const BAND_SHAPE_DB: f32 = 36.0;

/// Speech counts above -46 dBFS, and keeps counting for a fifth of a second
/// after it falls, so the pill's dot does not blink between syllables.
const SPEAKING_FLOOR: f32 = 0.005;
const SPEAKING_HOLD_FRAMES: u32 = 12;

/// A finished dictation is transcribed in fixed-length chunks while the mic is
/// open, so a long take never has to fit one finished-file request that outlives
/// the desktop's patience. Five seconds is the chunk the person asked for; the
/// final chunk of a turn is whatever audio arrived before the stop.
pub const TRANSCRIPTION_CHUNK_SECONDS: u32 = 5;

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
            for (filter, band) in self.filters.iter_mut().zip(self.bands.iter_mut()) {
                let filtered = filter.push(mono);
                band.push(filtered.abs());
            }
            index = end;
        }
        self.cursor = to;
    }

    /// The current reading, and one step of the speaking hold.
    fn frame(&mut self) -> LevelFrame {
        let amplitude = self.power.value.max(0.0).sqrt();
        let rms = display_level(amplitude, LEVEL_FLOOR_DB, LEVEL_CEIL_DB);
        let measured: [f32; 5] =
            std::array::from_fn(|band| 20.0 * self.bands[band].value.max(1e-7).log10());
        let peak = measured.iter().copied().fold(f32::MIN, f32::max);
        let bands = if peak <= BAND_FLOOR_DB {
            [0.0; 5]
        } else {
            // Each band's distance below this frame's loudest one, over the
            // shape window: the quietest band still visible is 36 dB down.
            std::array::from_fn(|band| {
                ((measured[band] - (peak - BAND_SHAPE_DB)) / BAND_SHAPE_DB).clamp(0.0, 1.0)
            })
        };
        if amplitude > SPEAKING_FLOOR {
            self.speaking = SPEAKING_HOLD_FRAMES;
        } else {
            self.speaking = self.speaking.saturating_sub(1);
        }
        LevelFrame {
            rms,
            bands,
            is_speaking: self.speaking > 0,
        }
    }
}

/// A linear amplitude as a display level: [floor_db] is 0, [ceil_db] is 1.
///
/// The mapping is in decibels because loudness is: a linear scale would spend
/// most of a bar's height on levels nobody speaks at, and the first quiet word
/// would be indistinguishable from silence.
fn display_level(amplitude: f32, floor_db: f32, ceil_db: f32) -> f32 {
    let db = 20.0 * amplitude.max(1e-7).log10();
    ((db - floor_db) / (ceil_db - floor_db)).clamp(0.0, 1.0)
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
                let _ = stop_tx.send(());
                let _ = join.join();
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

fn wav_16k_mono(samples: &[f32], channels: usize, rate: u32) -> Vec<u8> {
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
        let mono = tone(48_000.0, 500.0, 0.25, 0.2);
        let stereo: Vec<f32> = mono.iter().flat_map(|sample| [*sample, *sample]).collect();
        let mut one = Meter::new(48_000.0, 1);
        one.fold(&mono, 0, mono.len());
        let mut two = Meter::new(48_000.0, 2);
        two.fold(&stereo, 0, stereo.len());
        let (mono_level, stereo_level) = (one.frame().rms, two.frame().rms);
        assert!(
            (mono_level - stereo_level).abs() < 0.02,
            "mono read {mono_level}, stereo read {stereo_level}"
        );
    }

    #[test]
    fn folding_no_new_audio_leaves_the_reading_alone() {
        let mut meter = Meter::new(48_000.0, 1);
        let samples = tone(48_000.0, 300.0, 0.4, 0.2);
        meter.fold(&samples, 0, samples.len());
        let first = meter.frame().rms;
        meter.fold(&samples, samples.len(), samples.len());
        let second = meter.frame().rms;
        assert_eq!(first, second);
    }
}
