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

const TARGET_RATE: u32 = 16_000;

struct Active {
    stop: Sender<()>,
    join: JoinHandle<Result<Vec<u8>, String>>,
}

/// One capture at a time. `start` fails rather than silently stacking streams.
#[derive(Default)]
pub struct LocalRecorder {
    active: Mutex<Option<Active>>,
}

impl LocalRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens the default input device and starts collecting samples. Returns
    /// only once the stream is actually playing, so a refused permission is a
    /// start error rather than an empty transcript later.
    pub fn start(&self) -> Result<(), String> {
        let mut active = self.active.lock().unwrap_or_else(|error| error.into_inner());
        if active.is_some() {
            return Err("A recording is already in progress.".into());
        }
        let (stop_tx, stop_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = thread::spawn(move || capture(stop_rx, ready_tx));
        match ready_rx.recv_timeout(Duration::from_secs(6)) {
            Ok(Ok(())) => {
                *active = Some(Active {
                    stop: stop_tx,
                    join,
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
            return Err("There is no recording to stop.".into());
        };
        let _ = active.stop.send(());
        match active.join.join() {
            Ok(result) => result,
            Err(_) => Err("The microphone thread stopped unexpectedly.".into()),
        }
    }

    pub fn is_recording(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }
}

fn capture(
    stop: Receiver<()>,
    ready: Sender<Result<(), String>>,
) -> Result<Vec<u8>, String> {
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

    let samples: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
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
                        out.extend(
                            data.iter()
                                .map(|value| (*value as f32 - 32768.0) / 32768.0),
                        );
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
    let _ = ready.send(Ok(()));
    let _ = stop.recv();
    drop(stream);

    if let Some(error) = failure
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        return Err(format!("The microphone stream failed: {error}"));
    }
    let samples = samples
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    if samples.len() < (rate as usize / 5) * channels {
        return Err("The recording was too short to transcribe.".into());
    }
    Ok(wav_16k_mono(&samples, channels, rate))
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
