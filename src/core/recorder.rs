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

/// How much captured speech a meter frame averages over. Long enough to ride
/// out a quiet preamble, short enough that a reply-sized window still shows the
/// person's current words rather than an old take.
pub const METER_SECONDS: u32 = 5;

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

/// One capture at a time. `start` fails rather than silently stacking streams.
#[derive(Default)]
pub struct LocalRecorder {
    active: Mutex<Option<Active>>,
    /// Sample offset of the next unfinished chunk boundary. Reset per recording.
    next_chunk_at: Mutex<usize>,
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
    pub fn stop(&self) -> Result<Vec<u8>, String> {
        let active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let Some(active) = active else {
            return Err("Nothing was recording — press the key to start a dictation.".into());
        };
        let _ = active.stop.send(());
        match active.join.join() {
            Ok(Ok(())) => {
                let samples = active
                    .samples
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .clone();
                if samples.len() < (active.rate as usize / 5) * active.channels {
                    return Err(
                        "That was shorter than 0.2 s — hold the key while you speak.".into(),
                    );
                }
                Ok(wav_16k_mono(&samples, active.channels, active.rate))
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err("The microphone thread stopped unexpectedly.".into()),
        }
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

    /// The pill's meter frame for the last [seconds] of capture, from the
    /// samples this recorder owns.
    ///
    /// The pill's waveform is motion, and a motion source has to exist: the
    /// frames a dictation client takes from a desktop come over the event
    /// socket, and a desktop that is not running its own voice session while
    /// an extension owns the microphone pushes flat levels — the wave then
    /// reads as a still image no matter how loud the person is. The samples
    /// this recorder holds are the same ones the transcript is cut from, so
    /// the pill meters what was actually said rather than what the desktop
    /// remembered.
    pub fn meter(&self, seconds: u32) -> Option<LevelFrame> {
        let held = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let active = held.as_ref()?;
        let channels = active.channels.max(1);
        let window = (active.rate as usize)
            .saturating_mul(seconds.max(1) as usize)
            .saturating_mul(channels);
        let samples = active.samples.lock().ok()?;
        let start = samples.len().saturating_sub(window);
        let slice = &samples[start..];
        let mono: Vec<f32> = if channels <= 1 {
            slice.to_vec()
        } else {
            slice
                .chunks(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32)
                .collect()
        };
        let count = mono.len().max(1);
        let mut band_sums = [0.0f32; 5];
        for (index, sample) in mono.iter().enumerate() {
            let value = sample.clamp(-1.0, 1.0);
            band_sums[(index * 5) / count] += value * value;
        }
        let mut bands = [0.0f32; 5];
        for (band, sum) in band_sums.iter().enumerate() {
            let begin = (count * band) / 5;
            let end = (count * (band + 1)) / 5;
            let len = (end.max(begin)).saturating_sub(begin).max(1) as f32;
            bands[band] = ((*sum) / len).sqrt();
        }
        let sum_squares = band_sums.iter().sum::<f32>();
        let rms = (sum_squares / count as f32).sqrt();
        Some(LevelFrame {
            rms,
            bands,
            is_speaking: rms > 0.001,
        })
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
