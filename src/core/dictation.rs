//! The dictation turn: idle → listening → polishing → done.
//!
//! One rule: nothing pastes without a committed `transcriptFinal` plus an
//! explicit user gesture (release, Enter, or Insert). Interim text is display
//! only. A turn that is superseded (release then summon before polish lands)
//! never inserts: every turn carries a generation, and only the latest may
//! paste — the same discipline as the desktop's voice turn loop.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a release waits for a second press before it really stops the
/// mic. Long enough to catch a double tap, short enough to feel like a release.
pub const DOUBLE_PRESS_MS: u64 = 260;

/// A hold shorter than this is a tap, not a dictation. Holding the key is the
/// gesture; tapping it is how the double tap that starts hands-free begins, so a
/// tap that is not followed by a second one is told what to do instead of being
/// silently discarded.
pub const TAP_MAX_MS: u64 = 1_000;

/// How long after a tap's release a second press may arrive and turn the turn
/// into a hands-free one.
pub const DOUBLE_TAP_WINDOW_MS: u64 = 380;

/// A take at least this long counts as a long dictation: its words are shown on
/// a card with a Copy button once they are in, and cancelling it offers an Undo.
pub const LONG_TAKE_SECS: u64 = 8;

/// How long a cancelled long take is kept so Undo can bring it back.
pub const UNDO_KEEP_MS: u64 = 6_000;

/// A stop that never produces a transcript would leave the pill recording
/// forever. After this long the turn gives up and says so.
pub const FINAL_TIMEOUT_MS: u64 = 20_000;

use crate::core::bridge::Bridge;
use crate::core::dictionary::Dictionary;
use crate::core::inserter::{plan_insert, refusal_message, InsertPlan};
use crate::core::polish::{apply_dictionary, apply_vocabulary, dictionary_hint, polish_system};
use crate::core::engines::EngineProfile;
use crate::core::recorder::{wav_16k_mono, LocalRecorder};
use crate::core::retry::Backoff;
use crate::core::segments::{QueueConfig, SegmentQueue, Speed, Status, Transcriber};
use crate::core::vad::Segmenter;
use crate::core::snippets::Snippets;
use crate::core::{DictationEvent, EventSink, UiEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TurnPhase {
    #[default]
    Idle,
    Listening,
    Polishing,
    Done,
}

pub struct DictationManager {
    data_root: PathBuf,
    store: PathBuf,
    sink: EventSink,
    generation: Mutex<u64>,
    phase: Mutex<TurnPhase>,
    raw: Mutex<String>,
    /// Hands-free: the key came back up but the mic stays open until a
    /// commit, a discard, or another press.
    hands_free: Mutex<bool>,
    /// Every stop request takes a ticket. A deferred stop only fires while
    /// its ticket is still the latest — a double press spends a new one.
    stop_epoch: Mutex<u64>,
    /// When the turn was told to stop — the key release, or the ✓. Everything
    /// after it is measured from here, because "how long until my words
    /// appear" is asked from the moment the person finished speaking.
    stop_requested_at: Mutex<Option<Instant>>,
    /// A release that has not settled yet: the microphone is closed, the take
    /// is transcribed, and only the end of the turn waits out the double-press
    /// window. A press in that window continues the turn instead of ending it.
    release_pending: Mutex<bool>,
    /// The app that was focused when the turn started. Looking it up at
    /// paste time would name Wisper itself after a click on the pill.
    target: Mutex<String>,
    recorder: LocalRecorder,
    /// The ordered queue of voice segments being transcribed in the
    /// background while the microphone keeps listening.
    queue: Mutex<Option<Arc<SegmentQueue>>>,
    /// Cuts the open microphone into segments at pauses.
    segmenter: Mutex<Option<Segmenter>>,
    /// How this turn's engine is cut and waited for.
    profile: Mutex<EngineProfile>,
    /// How fast this Mac has transcribed, carried from queue to queue so the
    /// whole-take fallback is not sized as if nothing were known.
    speed: Speed,
    /// Done was pressed and the queue is being waited for: the turn is
    /// working, not stuck, however long the engine takes.
    draining: AtomicBool,
    /// When the key went down on the turn that is live.
    press_started: Mutex<Option<Instant>>,
    /// The press that ended a hands-free turn has a release of its own, which
    /// must not start a second stop.
    ignore_release: AtomicBool,
    /// The turn was hands-free at some point: it is a long dictation however
    /// short the final stretch was.
    was_hands_free: AtomicBool,
    /// How long the last take was spoken, fixed at the stop.
    take_seconds: Mutex<f32>,
    /// A cancelled long take: its whole recording, kept briefly for Undo.
    stash: Mutex<Option<(u64, Vec<u8>)>>,
}

impl DictationManager {
    /// Where the desktop's discovery file is looked for.
    pub fn data_root(&self) -> &std::path::Path {
        &self.data_root
    }

    pub fn new(data_root: PathBuf, store: PathBuf, sink: EventSink) -> Self {
        Self {
            data_root,
            store,
            sink,
            generation: Mutex::new(0),
            phase: Mutex::new(TurnPhase::Idle),
            raw: Mutex::new(String::new()),
            hands_free: Mutex::new(false),
            stop_epoch: Mutex::new(0),
            stop_requested_at: Mutex::new(None),
            release_pending: Mutex::new(false),
            target: Mutex::new(String::new()),
            recorder: LocalRecorder::new(),
            queue: Mutex::new(None),
            segmenter: Mutex::new(None),
            profile: Mutex::new(EngineProfile::for_engine("", None)),
            speed: Speed::default(),
            draining: AtomicBool::new(false),
            press_started: Mutex::new(None),
            ignore_release: AtomicBool::new(false),
            was_hands_free: AtomicBool::new(false),
            take_seconds: Mutex::new(0.0),
            stash: Mutex::new(None),
        }
    }

    fn next_generation(&self) -> u64 {
        let mut generation = self.generation.lock().unwrap();
        *generation += 1;
        *generation
    }

    pub fn phase(&self) -> TurnPhase {
        *self.phase.lock().unwrap()
    }

    /// Hotkey pressed: open this Mac's microphone and record locally.
    pub fn start(self: &Arc<Self>) {
        let generation = self.next_generation();
        *self.phase.lock().unwrap() = TurnPhase::Listening;
        *self.raw.lock().unwrap() = String::new();
        *self
            .stop_requested_at
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        self.set_release_pending(false);
        self.end_queue();
        self.was_hands_free.store(false, Ordering::SeqCst);
        *self.stash.lock().unwrap_or_else(|e| e.into_inner()) = None;
        (self.sink)(UiEvent::Dictation(DictationEvent::Listening));
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            let result = this.recorder.start();
            eprintln!("meliora-wisper: microphone open: {:?}", result);
            // Partial words only start after the microphone is really open:
            // asking for a decode of silence would burn an engine pass to show
            // nothing.
            if result.is_ok() {
                // Which microphone is open, so the pill can say so.
                (this.sink)(UiEvent::Dictation(DictationEvent::Microphone {
                    name: crate::core::recorder::input_device_name(),
                }));
                this.begin_queue();
                this.spawn_partials(generation);
                this.spawn_segments(generation);
                this.spawn_levels(generation);
            }
            if let Err(error) = result {
                // The mic never opened, so the turn is over — not listening.
                // Leaving the phase alone parks the pill in its recording
                // shape (waveform + ✓/✕) until the idle timeout fires.
                if this.is_current(generation) {
                    *this.phase.lock().unwrap() = TurnPhase::Idle;
                    this.set_hands_free(false);
                    (this.sink)(UiEvent::Dictation(DictationEvent::Failed {
                        message: error,
                    }));
                }
            }
        });
    }

    /// Build this turn's queue and read the engine's class from the desktop.
    fn begin_queue(self: &Arc<Self>) {
        let selected = crate::core::models::read_stt_model(&self.store);
        let models = Bridge::connect(&self.data_root)
            .and_then(|bridge| bridge.stt_models())
            .unwrap_or_default();
        let profile = EngineProfile::for_selection(&selected, &models);
        *self.profile.lock().unwrap_or_else(|e| e.into_inner()) = profile;
        *self.segmenter.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.draining.store(false, Ordering::SeqCst);
        let queue = self.make_queue(profile, &selected);
        *self.queue.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(queue));
    }

    fn make_queue(&self, profile: EngineProfile, selected: &str) -> SegmentQueue {
        let sink = self.sink.clone();
        SegmentQueue::start(
            QueueConfig {
                profile,
                model: (!selected.trim().is_empty()).then(|| selected.trim().to_string()),
                backoff: Backoff::default(),
                speed: Arc::clone(&self.speed),
                sleep: Arc::new(std::thread::sleep),
                on_status: Arc::new(move |status| {
                    sink(UiEvent::Dictation(status_event(&status)));
                }),
                on_text: Arc::new(|_| {}),
            },
            Arc::new(BridgeTranscriber {
                data_root: self.data_root.clone(),
            }),
        )
    }

    fn end_queue(&self) {
        self.draining.store(false, Ordering::SeqCst);
        if let Some(queue) = self
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            queue.cancel();
        }
        *self.segmenter.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Voice-activity segmentation while the mic is open: a pause of about two
    /// seconds closes a segment, which goes into the queue to be transcribed in
    /// the background while the mic keeps listening.
    fn spawn_segments(self: &Arc<Self>, generation: u64) {
        let this = Arc::clone(self);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(150));
            if !this.is_current(generation) || this.phase() != TurnPhase::Listening {
                return;
            }
            this.cut_segments(false);
        });
    }

    /// Cut whatever the microphone has closed (everything, when [finish]) and
    /// queue it in spoken order.
    fn cut_segments(&self, finish: bool) {
        let Some(queue) = self.queue.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return;
        };
        let profile = *self.profile.lock().unwrap_or_else(|e| e.into_inner());
        let mut segmenter = self.segmenter.lock().unwrap_or_else(|e| e.into_inner());
        let closed = self.recorder.with_take(|samples, channels, rate| {
            let segmenter = segmenter.get_or_insert_with(|| Segmenter::new(&profile, channels, rate));
            let found = if finish {
                segmenter.finish(samples).into_iter().collect()
            } else {
                segmenter.push(samples)
            };
            let per_second = (rate as usize * channels) as f32;
            found
                .into_iter()
                .map(|segment| {
                    let seconds = segment.range.len() as f32 / per_second;
                    let wav = wav_16k_mono(&samples[segment.range], channels, rate);
                    (segment.voiced, wav, seconds)
                })
                .collect::<Vec<_>>()
        });
        drop(segmenter);
        for (voiced, wav, seconds) in closed.unwrap_or_default() {
            // A stretch of room with nobody talking is not worth a request.
            if voiced {
                queue.push(wav, seconds);
            }
        }
    }

    /// Transcribe one finished clip through the whole error layer: backoff,
    /// Retry-After, model-ready waiting and engine fallback.
    fn transcribe_whole(&self, wav: Vec<u8>, seconds: f32) -> Result<String, String> {
        let profile = *self.profile.lock().unwrap_or_else(|e| e.into_inner());
        let selected = crate::core::models::read_stt_model(&self.store);
        let queue = self.make_queue(profile, &selected);
        queue.push(wav, seconds);
        let drained = queue.drain();
        if drained.complete() {
            Ok(crate::core::inserter::combine_chunks(&drained.texts))
        } else {
            Err(drained.message.unwrap_or_else(|| {
                "Meliora Desktop did not return the words in time. Your recording is kept — try again."
                    .to_string()
            }))
        }
    }

    /// A committed line from the socket (already announced as `Polishing` by
    /// the session). Starts polish on a worker thread so the socket pump
    /// never blocks on the Brain. `chunked` says whether the words came from
    /// the chunk log rather than a single finished-file transcription.
    pub fn on_final(self: &Arc<Self>, text: String, app: String, chunked: bool) {
        let generation = self.next_generation();
        *self.phase.lock().unwrap() = TurnPhase::Polishing;
        *self.raw.lock().unwrap() = text.clone();
        let worker = Worker {
            manager: Arc::clone(self),
            data_root: self.data_root.clone(),
            store: self.store.clone(),
            sink: self.sink.clone(),
        };
        std::thread::spawn(move || {
            worker.polish_and_emit(generation, text, app, chunked);
        });
    }

    /// Stop the capture and finish the turn the current epoch started.
    pub fn stop(self: &Arc<Self>) {
        self.finish_turn(self.epoch());
    }

    /// The release, as the state machine sees it now.
    ///
    /// The microphone goes back at once and the last open segment is queued
    /// for transcription while the double-press window runs down. Only the end
    /// of the turn waits: a second press resumes capture onto the same take
    /// (the segments already queued stay valid and the next one starts where
    /// this one ended), so the single release pays the window once, after
    /// everything that could be started has started.
    fn settle_release(self: &Arc<Self>, epoch: u64) {
        let pausing = Instant::now();
        self.recorder.pause();
        eprintln!(
            "meliora-wisper: turn timings: microphone {:?}",
            pausing.elapsed()
        );
        self.cut_segments(true);

        std::thread::sleep(Duration::from_millis(DOUBLE_PRESS_MS));
        if self.epoch() != epoch {
            // A second press continued the turn.
            return;
        }
        self.set_release_pending(false);
        self.finish_turn(epoch);
    }

    /// Finish the turn [epoch] started: queue the last segment, wait for every
    /// segment to be answered, then `on_final`.
    ///
    /// Done never races the queue. The processing state stays up for as long
    /// as any segment is queued or in flight, and the transcript is the
    /// segments' text in spoken order. Whatever fails keeps its audio.
    fn finish_turn(self: &Arc<Self>, epoch: u64) {
        let this = Arc::clone(self);
        // Set before the thread starts so the give-up timer never fires on a
        // turn that is merely waiting for its engine.
        this.draining.store(true, Ordering::SeqCst);
        std::thread::spawn(move || {
            if this.epoch() != epoch {
                this.draining.store(false, Ordering::SeqCst);
                return;
            }
            this.cut_segments(true);
            let stopping = Instant::now();
            let whole = this.recorder.stop();
            let microphone = stopping.elapsed();
            let seconds = this.take_seconds();
            let Some(queue) = this.queue.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
                this.fail_turn("Nothing was recorded — try again.".to_string());
                return;
            };
            if queue.len() == 0 {
                // The VAD heard no voice. A take that is not clearly empty
                // still goes to the engine whole, so a quiet speaker's words
                // are never discarded by a threshold.
                match &whole {
                    Ok(wav) if seconds >= 0.5 => {
                        queue.push(wav.clone(), seconds);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        this.fail_turn(error.clone());
                        return;
                    }
                }
            }
            let transcribing = Instant::now();
            let drained = queue.drain();
            eprintln!(
                "meliora-wisper: turn timings: microphone {microphone:?}, queue drained {:?}",
                transcribing.elapsed()
            );
            if this.epoch() != epoch {
                this.draining.store(false, Ordering::SeqCst);
                return;
            }
            let text = if drained.complete() {
                crate::core::inserter::combine_chunks(&drained.texts)
            } else if drained.refused {
                this.fail_turn(drained.message.unwrap_or_default());
                return;
            } else {
                // Some segment could not be answered. Its audio is still
                // held, and the whole take is the one thing that always
                // stands for every word: ask for it through the same layer.
                let Ok(wav) = whole else {
                    this.fail_turn(drained.message.unwrap_or_default());
                    return;
                };
                match this.transcribe_whole(wav.clone(), seconds) {
                    Ok(text) => text,
                    Err(message) => {
                        // Keep the recording where Undo can bring it back.
                        let generation = *this.generation.lock().unwrap();
                        *this.stash.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some((generation, wav));
                        this.fail_turn(message);
                        return;
                    }
                }
            };
            this.draining.store(false, Ordering::SeqCst);
            this.on_final(text, this.target(), false);
        });
    }

    /// End the turn with one plain sentence.
    fn fail_turn(&self, message: String) {
        self.draining.store(false, Ordering::SeqCst);
        *self.phase.lock().unwrap() = TurnPhase::Idle;
        self.set_hands_free(false);
        (self.sink)(UiEvent::Dictation(DictationEvent::Failed { message }));
    }

    /// The pill's meter while the turn is live, from the samples this recorder
    /// owns.
    ///
    /// The desktop answers dictation turns through its own voice session and
    /// pushes `voiceLevel` frames over the socket; a session that is not
    /// capturing pushes flat levels, and the pill's waveform would read as a
    /// still image even mid-sentence. The turn's own capture is the source
    /// that cannot be idle — this loop reads it and hands the frame to the
    /// same sink the socket frames use, so the pill animates with what was
    /// actually said. Cadence matches the desktop's ~60Hz meter tick.
    fn spawn_levels(self: &Arc<Self>, generation: u64) {
        let this = Arc::clone(self);
        std::thread::spawn(move || loop {
            std::thread::sleep(LEVELS_INTERVAL);
            if !this.is_current(generation) || this.phase() != TurnPhase::Listening {
                return;
            }
            let Some(frame) = this.recorder.meter(crate::core::recorder::METER_SECONDS) else {
                continue;
            };
            (this.sink)(UiEvent::Levels(frame));
        });
    }

    /// Live words while the key is held, for engines that decode as audio
    /// arrives. A chunked engine shows nothing until the turn is done: its
    /// segments are worked out in the background, and asking it to re-decode
    /// the open phrase every second is what used to exhaust the desktop's
    /// request budget.
    fn spawn_partials(self: &Arc<Self>, generation: u64) {
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            let profile = *this.profile.lock().unwrap_or_else(|e| e.into_inner());
            if !profile.streams() {
                return;
            }
            let selected = crate::core::models::read_stt_model(&this.store);
            let supported = Bridge::connect(&this.data_root)
                .and_then(|bridge| bridge.stt_models())
                .map(|models| partials_supported(&models, &selected))
                .unwrap_or(false);
            if !supported {
                return;
            }
            let selected_model = (!selected.trim().is_empty()).then(|| selected.clone());
            // No streaming route means no preview; the queue still produces
            // the transcript.
            this.stream_partials(generation, selected_model.as_deref());
        });
    }

    /// Live words from the desktop's streaming route. Returns false when the
    /// route is not there (the caller falls back to polling), true when this
    /// loop ran the turn, whether it ended cleanly or not.
    fn stream_partials(self: &Arc<Self>, generation: u64, model: Option<&str>) -> bool {
        let Ok(bridge) = Bridge::connect(&self.data_root) else {
            return false;
        };
        let session = match bridge.stream_start(model) {
            Ok(id) => id,
            Err(error) => {
                // 404/405/501: no such route here. Anything else (cloud-only
                // engine, no model) also means polling is the only option.
                eprintln!("meliora-wisper: no streaming route, polling instead: {error}");
                return false;
            }
        };
        let mut from = 0usize;
        let mut text = crate::core::bridge::StreamText::default();
        loop {
            std::thread::sleep(STREAM_INTERVAL);
            if !self.is_current(generation) || self.phase() != TurnPhase::Listening {
                break;
            }
            let Some((pcm, next)) = self.recorder.pcm_since(from) else {
                continue;
            };
            match bridge.stream_audio(&session, &pcm) {
                Ok(segments) => {
                    from = next;
                    text.apply(&segments);
                    let running = text.text();
                    if !running.is_empty() && self.is_current(generation) {
                        (self.sink)(UiEvent::Interim { text: running });
                    }
                }
                Err(error) => {
                    // Not retried with the same audio: the offset is kept, so
                    // the next pass resends it together with what is new.
                    if !error.retryable() {
                        eprintln!("meliora-wisper: live stream stopped: {error}");
                        break;
                    }
                    // A rate limit is waited out, not asked about again at
                    // the next tick: the preview is the first thing to give
                    // way to the transcript's own requests.
                    std::thread::sleep(
                        error
                            .retry_after()
                            .unwrap_or(Duration::from_secs(5))
                            .min(Duration::from_secs(30)),
                    );
                }
            }
        }
        // The session is closed whatever ended the turn; its text is display
        // only, the transcript still comes from the finished clip.
        let _ = bridge.stream_finish(&session);
        true
    }

    pub fn cancel(self: &Arc<Self>) {
        // A long take is worth more than a keystroke: it is kept for a few
        // seconds so a cancel that was a slip can be undone.
        let was_listening = self.phase() == TurnPhase::Listening;
        let long = self.was_hands_free.load(Ordering::SeqCst)
            || self
                .press_started
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .map(|at| at.elapsed() >= Duration::from_secs(LONG_TAKE_SECS))
                .unwrap_or(false);
        let kept = if was_listening && long {
            self.recorder.stop().ok()
        } else {
            None
        };
        let generation = self.next_generation();
        self.bump_epoch();
        self.end_queue();
        self.set_hands_free(false);
        *self.phase.lock().unwrap() = TurnPhase::Idle;
        self.set_release_pending(false);
        self.recorder.discard();
        let undoable = kept.is_some();
        if let Some(wav) = kept {
            *self.stash.lock().unwrap_or_else(|e| e.into_inner()) = Some((generation, wav));
            let this = Arc::clone(self);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(UNDO_KEEP_MS));
                let mut slot = this.stash.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(slot.as_ref(), Some((kept_for, _)) if *kept_for == generation) {
                    *slot = None;
                }
            });
        }
        (self.sink)(UiEvent::Dictation(DictationEvent::Cancelled { undoable }));
    }

    /// Bring a cancelled long take back: it is transcribed and goes the way a
    /// finished one does.
    pub fn undo_cancel(self: &Arc<Self>) -> bool {
        let Some((_, wav)) = self.stash.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return false;
        };
        *self.phase.lock().unwrap() = TurnPhase::Listening;
        self.mark_stop_requested();
        (self.sink)(UiEvent::Dictation(DictationEvent::Restored));
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            this.draining.store(true, Ordering::SeqCst);
            let seconds = this.take_seconds();
            let result = this.transcribe_whole(wav, seconds);
            this.draining.store(false, Ordering::SeqCst);
            match result {
                Ok(text) => this.on_final(text, this.target(), false),
                Err(message) => this.fail_turn(message),
            }
        });
        true
    }

    pub fn hands_free(&self) -> bool {
        *self.hands_free.lock().unwrap()
    }

    fn set_hands_free(&self, on: bool) {
        let mut flag = self.hands_free.lock().unwrap();
        if on {
            self.was_hands_free.store(true, Ordering::SeqCst);
        }
        if *flag != on {
            *flag = on;
            (self.sink)(UiEvent::Dictation(DictationEvent::HandsFree { on }));
        }
    }

    /// The app the user was in when the turn started. Recorded off the UI
    /// thread by the view; empty until the lookup lands.
    pub fn set_target(&self, app: String) {
        *self.target.lock().unwrap() = app;
    }

    pub fn target(&self) -> String {
        self.target.lock().unwrap().clone()
    }

    /// Whether a release is still inside its double-press window.
    fn release_pending(&self) -> bool {
        *self
            .release_pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn set_release_pending(&self, pending: bool) {
        *self
            .release_pending
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = pending;
    }

    /// Forget the stop clock: a turn that was continued is measured from the
    /// release that ends it, not from the tap that paused it.
    fn reset_stop_requested(&self) {
        *self
            .stop_requested_at
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }

    /// Stamp the moment the turn was told to stop, once: a release that is
    /// followed by its own deferred stop keeps the earlier, truthful instant.
    fn mark_stop_requested(&self) {
        let mut at = self
            .stop_requested_at
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if at.is_none() {
            *at = Some(Instant::now());
            // The take's length is fixed here, at the stop, so the polish and
            // the paste that follow cannot count as speaking.
            let spoken = self
                .press_started
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .map(|start| start.elapsed().as_secs_f32())
                .unwrap_or(0.0);
            *self.take_seconds.lock().unwrap_or_else(|e| e.into_inner()) = spoken;
        }
    }

    /// How long it has been since the turn was told to stop, for the log lines
    /// that time a turn end to end.
    pub fn since_stop_requested(&self) -> Option<Duration> {
        self.stop_requested_at
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .map(|at| at.elapsed())
    }

    fn epoch(&self) -> u64 {
        *self.stop_epoch.lock().unwrap()
    }

    fn bump_epoch(&self) -> u64 {
        let mut epoch = self.stop_epoch.lock().unwrap();
        *epoch += 1;
        *epoch
    }

    /// Hotkey down. Hold starts a turn; a second press on a live hold turn
    /// upgrades it to hands-free; hands-free finishes on the next press.
    pub fn press(self: &Arc<Self>) {
        // A release has closed the microphone and is waiting out the
        // double-press window: this press is the second tap, so the turn
        // continues — the same take, hands-free — rather than a new one
        // starting and the words so far being thrown away.
        if press_continues(
            self.phase(),
            self.release_pending(),
            self.recorder.is_paused(),
        ) {
            self.set_release_pending(false);
            // Stand the deferred finish down, and give the turn a fresh clock:
            // it is measured from the release that really ends it.
            self.bump_epoch();
            self.reset_stop_requested();
            match self.recorder.resume() {
                Ok(()) => {
                    (self.sink)(UiEvent::Dictation(DictationEvent::Resumed));
                    self.set_hands_free(true)
                }
                Err(error) => {
                    // The microphone will not reopen, so this turn cannot go on.
                    self.bump_epoch();
                    *self.phase.lock().unwrap() = TurnPhase::Idle;
                    self.set_hands_free(false);
                    self.recorder.discard();
                    (self.sink)(UiEvent::Dictation(DictationEvent::Failed {
                        message: error,
                    }));
                }
            }
            return;
        }
        // The key is down while the last take is still being polished: that
        // take is superseded, not waited for. Ignoring the press is what made
        // fn "sometimes not respond" — it was heard, logged and dropped
        // while the Brain was still answering the previous dictation.
        if self.phase() == TurnPhase::Polishing {
            eprintln!("meliora-wisper: key down during polish; starting a new take");
            self.next_generation();
            self.bump_epoch();
            self.set_release_pending(false);
            self.set_hands_free(false);
            *self.phase.lock().unwrap() = TurnPhase::Idle;
            self.recorder.discard();
        }
        match press_gesture(self.phase(), self.hands_free()) {
            Gesture::StartHold => {
                self.ignore_release.store(false, Ordering::SeqCst);
                *self.press_started.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(Instant::now());
                self.set_hands_free(false);
                self.start();
            }
            Gesture::UpgradeHandsFree => {
                // Spend the pending stop from the release that just happened.
                self.bump_epoch();
                self.set_hands_free(true);
            }
            Gesture::Stop | Gesture::Finish => {
                // This press ends the turn; the key's release is not a stop.
                self.ignore_release.store(true, Ordering::SeqCst);
                self.stop_now();
            }
            other => {
                eprintln!(
                    "meliora-wisper: key down ignored ({other:?} in {:?})",
                    self.phase()
                );
            }
        }
    }

    /// Hotkey up. The stop is deferred by `DOUBLE_PRESS_MS` so a second press
    /// can keep the turn alive instead of losing the first words.
    pub fn release(self: &Arc<Self>) {
        if self.ignore_release.swap(false, Ordering::SeqCst) {
            return;
        }
        if release_gesture(self.phase(), self.hands_free()) != Gesture::Stop {
            return;
        }
        // A short hold is a tap. It might be the first half of the double tap
        // that starts hands-free, so the verdict waits for a second press.
        let held = self
            .press_started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|at| at.elapsed());
        if held.is_some_and(|held| held < Duration::from_millis(TAP_MAX_MS)) {
            self.tap_release();
            return;
        }
        // The release is when the person stopped speaking, so it starts the
        // clock — not the stop the double-press wait defers.
        self.mark_stop_requested();
        self.set_release_pending(true);
        (self.sink)(UiEvent::Dictation(DictationEvent::Finishing));
        let epoch = self.bump_epoch();
        let this = Arc::clone(self);
        // The give-up timer belongs to the release too, not only to a stop: a
        // release whose words never arrive would otherwise leave a turn that
        // believes it is listening to a microphone that is already closed.
        let deadline = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(FINAL_TIMEOUT_MS));
            deadline.time_out(epoch);
        });
        std::thread::spawn(move || this.settle_release(epoch));
    }

    /// A release after a hold too short to dictate with.
    ///
    /// The microphone is paused and the turn waits for a second tap. If one
    /// comes (`press` sees a listening turn with nothing recording) the turn
    /// continues hands-free. If none does, there was nothing to hear: the take
    /// is thrown away and the pill says how to hold the key.
    fn tap_release(self: &Arc<Self>) {
        self.set_release_pending(true);
        self.recorder.pause();
        let epoch = self.bump_epoch();
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(DOUBLE_TAP_WINDOW_MS));
            if this.epoch() != epoch || this.phase() != TurnPhase::Listening {
                return;
            }
            this.next_generation();
            this.set_release_pending(false);
            this.recorder.discard();
            *this.phase.lock().unwrap() = TurnPhase::Idle;
            (this.sink)(UiEvent::Dictation(DictationEvent::TooShort));
        });
    }

    /// Tray "Dictate" / a click on the mic: no key is held, so it starts
    /// hands-free and the same verb finishes a live turn.
    pub fn toggle(self: &Arc<Self>) {
        match toggle_gesture(self.phase(), self.hands_free()) {
            Gesture::StartHandsFree => {
                self.set_hands_free(true);
                self.start();
            }
            Gesture::Finish => self.stop_now(),
            _ => {}
        }
    }

    /// The pill's ✓ while a turn is live: stop and let the final paste.
    pub fn finish(self: &Arc<Self>) {
        if self.phase() == TurnPhase::Listening {
            self.stop_now();
        }
    }

    fn stop_now(self: &Arc<Self>) {
        (self.sink)(UiEvent::Dictation(DictationEvent::Finishing));
        self.mark_stop_requested();
        self.set_release_pending(false);
        self.set_hands_free(false);
        let epoch = self.bump_epoch();
        self.stop();
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(FINAL_TIMEOUT_MS));
            this.time_out(epoch);
        });
    }

    /// A stopped turn whose transcript never arrived is over, not listening.
    fn time_out(&self, epoch: u64) {
        if self.epoch() != epoch || self.phase() != TurnPhase::Listening {
            return;
        }
        // Segments are still being transcribed: the turn is working, and the
        // queue gives up on its own when nothing moves for as long as this
        // engine could need.
        if self.draining.load(Ordering::SeqCst) {
            return;
        }
        // The turn gave up, so the capture has to go with it. Leaving the
        // stream open would leave the recorder busy with a turn nobody is
        // listening to, and the next start would meet "a recording is already
        // in progress" with an orphan microphone still open.
        self.set_release_pending(false);
        self.recorder.discard();
        self.set_hands_free(false);
        *self.phase.lock().unwrap() = TurnPhase::Idle;
        (self.sink)(UiEvent::Dictation(DictationEvent::Failed {
            message: "Meliora Desktop did not return the words in time. Try again.".to_string(),
        }));
    }

    /// How long the turn that is live (or just finished) has been going, in
    /// whole seconds.
    pub fn turn_seconds(&self) -> u64 {
        self.press_started
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|at| at.elapsed().as_secs())
            .unwrap_or(0)
    }

    /// Seconds the last take was spoken.
    pub fn take_seconds(&self) -> f32 {
        *self.take_seconds.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_current(&self, generation: u64) -> bool {
        *self.generation.lock().unwrap() == generation
    }

    pub fn mark_done(&self, generation: u64) {
        if self.is_current(generation) {
            *self.phase.lock().unwrap() = TurnPhase::Done;
        }
    }
}

/// A duration as whole milliseconds, or a word when the turn never asked to
/// stop — which is a bug worth seeing in the log rather than a zero.
fn elapsed_since(duration: Option<Duration>) -> String {
    duration
        .map(|elapsed| format!("{} ms", elapsed.as_millis()))
        .unwrap_or_else(|| "an unmeasured time".to_string())
}

struct Worker {
    manager: Arc<DictationManager>,
    data_root: PathBuf,
    store: PathBuf,
    sink: EventSink,
}

impl Worker {
    fn polish_and_emit(&self, generation: u64, raw: String, app: String, chunked: bool) {
        let dict = Dictionary::load(&self.store);
        let pairs = dict.pairs();
        let deterministic = apply_vocabulary(&apply_dictionary(&raw, &pairs), &dict.vocabulary());

        // Processed Dictations: the assistant rewrites the whole dictation in
        // the chosen voice, and always runs, whatever the formatting toggle says.
        let processed = crate::core::models::read_processed(&self.store);
        let system = if processed {
            let category = crate::core::polish::AppCategory::classify(&app);
            let style = crate::core::models::read_category_style(&self.store, category);
            crate::core::polish::processed_system(&dictionary_hint(&pairs, 40), &app, style)
        } else {
            let settings = load_app_style(&self.store, &app);
            polish_system(&dictionary_hint(&pairs, 40), &app, &settings)
        };

        let id = format!("wisper-{generation}");
        // The bool travels with the text: a deterministic fallback still
        // inserts, but the pill must say it was not the Brain that cleaned it.
        // Formatting is the person's toggle: off means the raw words go in as
        // spoken and no Brain pass runs at all.
        let format = processed || crate::core::models::read_format_transcripts(&self.store);
        let polishing = Instant::now();
        let mut fixes = 0u32;
        let (polished, fallback) = if format {
            match Bridge::connect(&self.data_root) {
                Ok(bridge) => match bridge.polish(&system, &deterministic, &id) {
                    Ok(reply) => {
                        eprintln!(
                            "meliora-wisper: polish answered with {} characters",
                            reply.trim().chars().count()
                        );
                        check_serving_while_refused(&bridge);
                        let (body, found) = crate::core::polish::split_fixes(&reply);
                        fixes = found;
                        (crate::core::polish::plain_text(&body), false)
                    }
                    Err(error) => {
                        if error.code() == "entitlement_required"
                            || error.code() == "sign_in_required"
                            || error.code() == "build_not_entitled"
                        {
                            // A superseded turn stays silent even here: the user
                            // already cancelled, and a refusal for a dead turn is
                            // a lie about the live one.
                            if self.manager.is_current(generation) {
                                (self.sink)(UiEvent::Dictation(DictationEvent::Failed {
                                    message: refusal_message(error.code()),
                                }));
                            }
                            return;
                        }
                        // Polish is best-effort: the deterministic text still inserts.
                        // A desktop whose on-device privacy checker is not
                        // running cannot send text to the Brain at all; that is
                        // a setting, not a fault, so it passes without a
                        // warning and without telling the person the Brain
                        // was unreachable.
                        if is_checker_down(&error) {
                            (deterministic.clone(), false)
                        } else {
                            eprintln!("meliora-wisper: polish fell back to deterministic: {error}");
                            (deterministic.clone(), true)
                        }
                    }
                },
                Err(error) => {
                    // The desktop went away mid-turn. Losing the sentence is
                    // worse than pasting it unpolished — and the pill says so.
                    eprintln!("meliora-wisper: polish fell back to deterministic: {error}");
                    (deterministic.clone(), true)
                }
            }
        } else {
            (raw.trim().to_string(), false)
        };

        // The user may have cancelled — or started a newer turn — while the
        // Brain worked. A superseded turn never inserts, not even its
        // fallback text.
        if !self.manager.is_current(generation) {
            return;
        }

        let snippets = Snippets::load(&self.store).pairs();
        // Formatting is the person's toggle, read per turn so a Settings
        // change reaches the next dictation without a relaunch. Off means the
        // words go in as spoken; on means the cleaned copy is shaped for
        // insertion.
        let format = processed || crate::core::models::read_format_transcripts(&self.store);
        let insertion = crate::core::inserter::insertion_text(format, &raw, &polished);
        let polish = polishing.elapsed();
        match plan_insert(&raw, &insertion, &snippets) {
            InsertPlan::Paste(text) => {
                // What was said, handed to the desktop so its memory can learn
                // from it. Off the turn's path: a slow or refusing desktop must
                // not delay the words reaching the page.
                {
                    let root = self.data_root.clone();
                    let said = text.clone();
                    std::thread::spawn(move || {
                        if let Ok(bridge) = Bridge::connect(&root) {
                            let _ = bridge.post_context(&said, &now_iso());
                        }
                    });
                }
                // The rest of the turn is the paste, which the view measures and
                // logs; together the lines account for release to inserted text.
                eprintln!(
                    "meliora-wisper: turn ready: polish {polish:?}, {} since the stop request",
                    elapsed_since(self.manager.since_stop_requested())
                );
                self.manager.mark_done(generation);
                let long = self.manager.was_hands_free.load(Ordering::SeqCst)
                    || self.manager.turn_seconds() >= LONG_TAKE_SECS;
                (self.sink)(UiEvent::Dictation(DictationEvent::Ready {
                    raw,
                    polished: text,
                    app,
                    fallback,
                    chunked,
                    long,
                    seconds: self.manager.take_seconds(),
                    fixes,
                }));
            }
            InsertPlan::Skip => {
                (self.sink)(UiEvent::Dictation(DictationEvent::Failed {
                    message: "There was nothing to insert.".to_string(),
                }));
            }
        }
    }
}

/// How often new audio is sent to the streaming route. The desktop decodes a
/// sliding window every 500 ms; sending a little faster keeps it fed.
const STREAM_INTERVAL: Duration = Duration::from_millis(400);

/// How often the pill's own meter frame is emitted while a turn is live.
const LEVELS_INTERVAL: Duration = Duration::from_millis(16);

/// Whether a polish refusal is the desktop's on-device sensitive-data checker
/// not running.
fn is_checker_down(error: &crate::core::bridge::BridgeError) -> bool {
    error.message().contains("sensitive-data checker")
}

/// The desktop, as the queue's transcriber. A fresh connection per request:
/// the discovery file is the truth about which desktop is running.
struct BridgeTranscriber {
    data_root: PathBuf,
}

impl Transcriber for BridgeTranscriber {
    fn transcribe(
        &self,
        wav: &[u8],
        model: Option<&str>,
        timeout: Duration,
    ) -> Result<String, crate::core::bridge::BridgeError> {
        Bridge::connect(&self.data_root)
            .and_then(|bridge| bridge.transcribe_within(wav, model, timeout))
    }
}

/// What the queue's status means to the pill.
fn status_event(status: &Status) -> DictationEvent {
    let (state, pending, seconds) = match status {
        Status::Working { pending } => ("working", *pending, 0),
        Status::Preparing => ("preparing", 0, 0),
        Status::Waiting { seconds } => ("waiting", 0, *seconds),
        Status::FellBack => ("fellBack", 0, 0),
    };
    DictationEvent::Status {
        state: state.to_string(),
        pending,
        seconds,
    }
}

/// Whether [selected] can answer a live pass right now.
///
/// An empty selection means the desktop's own choice, which the list does not
/// name; the first pass then decides, and an error stops the loop. A named
/// engine must be in the catalog and available — a row that is missing is a
/// model the desktop cannot run at all.
pub fn partials_supported(models: &[crate::core::models::SttModel], selected: &str) -> bool {
    let selected = selected.trim();
    if selected.is_empty() {
        return !models.is_empty();
    }
    // A Whisper size (`whisper-cpp-small`) is the whisper.cpp engine at that
    // size: the catalog lists the engine, so the size is asked about as it.
    let engine = if selected.starts_with("whisper-cpp-") {
        "whisper-cpp"
    } else {
        selected
    };
    models
        .iter()
        .any(|model| model.id == engine && model.available)
}

/// A desktop that serves our call while its own health says refused is the
/// paid bypass this app must not be. One advisory signal; the desktop decides.
fn check_serving_while_refused(bridge: &Bridge) {
    let gate = bridge.health().ok().filter(|health| !health.is_entitled());
    if let Some(health) = gate {
        crate::core::session::report_observation(
            &bridge.info,
            "lease_missing_but_serving",
            "hard",
            200,
            &health.capabilities,
            &health.risk_nonce,
        );
    }
}

fn load_app_style(store: &std::path::Path, app: &str) -> String {
    let path = store.join("styles.json");
    if std::fs::read_to_string(&path).is_err() {
        // First run: seed two honest examples so the file explains itself.
        let _ = std::fs::write(
            &path,
            "{\n  \"default\": \"concise and faithful to my words\",\n  \"Mail\": \"formal and terse\",\n  \"Messages\": \"casual and brief\"\n}\n",
        );
        crate::core::restrict_file(&path);
    }
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
    value
        .get(app)
        .and_then(|v| v.as_str())
        .or_else(|| value.get("default").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string()
}

/// Record the outcome so the history pane stays truthful. Pure helper kept
/// beside the machine for the test that pins it.
pub fn history_text(raw: &str, polished: &str) -> String {
    if polished.trim().is_empty() {
        raw.to_string()
    } else {
        polished.to_string()
    }
}

/// One gesture's intent, decided from the phase and the hands-free flag
/// alone. Pure, so the state machine is testable without a microphone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    StartHold,
    StartHandsFree,
    UpgradeHandsFree,
    Stop,
    Finish,
    Ignore,
}

pub fn press_gesture(phase: TurnPhase, hands_free: bool) -> Gesture {
    match phase {
        TurnPhase::Idle | TurnPhase::Done => Gesture::StartHold,
        TurnPhase::Listening if hands_free => Gesture::Stop,
        TurnPhase::Listening => Gesture::UpgradeHandsFree,
        TurnPhase::Polishing => Gesture::Ignore,
    }
}

/// Whether a press continues a turn whose release has not finished yet.
///
/// A release closes the microphone and pauses the take, so between the release
/// and the end of the double-press window the turn is *listening with nothing
/// recording*. A press then is the second tap: it reopens the microphone onto
/// the same take and the turn goes on hands-free. It is not an upgrade (there
/// is nothing to upgrade) and must never start a new turn, which would throw
/// away the words already captured.
///
/// Pure, like the gesture table it extends, so the rule is testable without a
/// microphone.
pub fn press_continues(phase: TurnPhase, release_pending: bool, paused: bool) -> bool {
    phase == TurnPhase::Listening && (release_pending || paused)
}

pub fn release_gesture(phase: TurnPhase, hands_free: bool) -> Gesture {
    match phase {
        TurnPhase::Listening if !hands_free => Gesture::Stop,
        _ => Gesture::Ignore,
    }
}

pub fn toggle_gesture(phase: TurnPhase, _hands_free: bool) -> Gesture {
    match phase {
        TurnPhase::Idle | TurnPhase::Done => Gesture::StartHandsFree,
        TurnPhase::Listening => Gesture::Finish,
        TurnPhase::Polishing => Gesture::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_privacy_checker_is_a_quiet_fallback() {
        let down = crate::core::bridge::BridgeError::Http {
            status: 503,
            code: String::new(),
            message: "The on-device sensitive-data checker is not running. Start it.".into(),
            retry_after: None,
        };
        assert!(is_checker_down(&down));
        let other = crate::core::bridge::BridgeError::NotRunning("closed".into());
        assert!(!is_checker_down(&other));
    }

    #[test]
    fn a_turn_waiting_on_its_queue_never_times_out() {
        let events: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&events);
        let dir = std::env::temp_dir().join("meliora-wisper-test");
        let manager = DictationManager::new(
            dir.clone(),
            dir,
            Arc::new(move |event| seen.lock().unwrap().push(format!("{event:?}"))),
        );
        *manager.phase.lock().unwrap() = TurnPhase::Listening;
        manager.draining.store(true, Ordering::SeqCst);
        let epoch = manager.epoch();
        manager.time_out(epoch);
        assert!(events.lock().unwrap().is_empty(), "no failure while queued");
        assert_eq!(manager.phase(), TurnPhase::Listening);
        // A stop that never reached the queue still gives up, in plain words.
        manager.draining.store(false, Ordering::SeqCst);
        manager.time_out(epoch);
        let log = events.lock().unwrap().join(" ");
        assert!(log.contains("did not return the words in time"));
        assert!(!log.contains("never sent"));
        assert_eq!(manager.phase(), TurnPhase::Idle);
    }

    #[test]
    fn a_status_becomes_a_pill_event() {
        match status_event(&Status::Waiting { seconds: 9 }) {
            DictationEvent::Status { state, seconds, .. } => {
                assert_eq!(state, "waiting");
                assert_eq!(seconds, 9);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn history_prefers_the_polished_text() {
        assert_eq!(
            history_text("hello um world", "Hello, world."),
            "Hello, world."
        );
        assert_eq!(history_text("hello", "  "), "hello");
    }

    fn test_manager() -> DictationManager {
        // These paths never touch the disk; the directories only fill the struct.
        let dir = std::env::temp_dir().join("meliora-wisper-test");
        DictationManager::new(dir.clone(), dir, Arc::new(|_| {}))
    }

    #[test]
    fn only_the_latest_turn_is_current() {
        let manager = test_manager();
        let first = manager.next_generation();
        let second = manager.next_generation();
        assert!(!manager.is_current(first));
        assert!(manager.is_current(second));
    }

    #[test]
    fn a_press_starts_a_hold_and_a_release_stops_it() {
        assert_eq!(press_gesture(TurnPhase::Idle, false), Gesture::StartHold);
        assert_eq!(release_gesture(TurnPhase::Listening, false), Gesture::Stop);
    }

    #[test]
    fn a_second_press_on_a_hold_upgrades_it() {
        assert_eq!(
            press_gesture(TurnPhase::Listening, false),
            Gesture::UpgradeHandsFree
        );
    }

    #[test]
    fn a_release_in_hands_free_mode_keeps_recording() {
        assert_eq!(release_gesture(TurnPhase::Listening, true), Gesture::Ignore);
    }

    #[test]
    fn a_press_inside_the_double_press_window_continues_the_turn() {
        // The microphone is paused and the release has not settled: continue.
        assert!(press_continues(TurnPhase::Listening, true, true));
        // The window has just closed but the take is still paused: still continue,
        // rather than leave a turn listening with nothing recording.
        assert!(press_continues(TurnPhase::Listening, false, true));
        // A live turn with the microphone open is the ordinary second press.
        assert!(!press_continues(TurnPhase::Listening, false, false));
        // Nothing to continue once the words are being polished.
        assert!(!press_continues(TurnPhase::Polishing, true, true));
        assert!(!press_continues(TurnPhase::Idle, true, true));
    }

    #[test]
    fn a_press_finishes_a_hands_free_turn() {
        assert_eq!(press_gesture(TurnPhase::Listening, true), Gesture::Stop);
    }

    #[test]
    fn a_tray_click_starts_hands_free_and_finishes_a_live_turn() {
        assert_eq!(
            toggle_gesture(TurnPhase::Idle, false),
            Gesture::StartHandsFree
        );
        assert_eq!(toggle_gesture(TurnPhase::Listening, false), Gesture::Finish);
        assert_eq!(toggle_gesture(TurnPhase::Polishing, true), Gesture::Ignore);
    }

    #[test]
    fn nothing_happens_while_the_brain_works() {
        assert_eq!(press_gesture(TurnPhase::Polishing, false), Gesture::Ignore);
        assert_eq!(
            release_gesture(TurnPhase::Polishing, false),
            Gesture::Ignore
        );
    }

    #[test]
    fn done_lands_only_on_the_current_turn() {
        let manager = test_manager();
        let first = manager.next_generation();
        *manager.phase.lock().unwrap() = TurnPhase::Polishing;
        let _second = manager.next_generation();
        manager.mark_done(first);
        assert_eq!(manager.phase(), TurnPhase::Polishing);
    }

    #[test]
    fn a_whisper_size_is_asked_about_as_the_whisper_engine() {
        let models = vec![crate::core::models::SttModel {
            id: "whisper-cpp".into(),
            label: "Whisper.cpp".into(),
            available: true,
            state: "ready".into(),
            progress: 1.0,
            detail: String::new(),
            streaming: None,
            selected: false,
        }];
        assert!(partials_supported(&models, "whisper-cpp-small"));
        assert!(!partials_supported(&models, "parakeet-ultra"));
    }

    #[test]
    fn partials_need_a_model_the_desktop_can_run() {
        let models = vec![
            crate::core::models::SttModel {
                id: "parakeet-ultra".into(),
                label: "Parakeet Ultra".into(),
                available: true,
                state: "ready".into(),
                progress: 1.0,
                detail: String::new(),
                streaming: None,
                selected: false,
            },
            crate::core::models::SttModel {
                id: "still-downloading".into(),
                label: "Still downloading".into(),
                available: false,
                state: "preparing".into(),
                progress: 0.4,
                detail: "downloading the weights".into(),
                streaming: None,
                selected: false,
            },
        ];
        // No stored choice: the desktop's own engine answers, and the list
        // being non-empty is what says a live pass has somewhere to go.
        assert!(partials_supported(&models, ""));
        assert!(partials_supported(&models, "parakeet-ultra"));
        // A named engine that is not ready, and one the desktop does not list,
        // both mean "do not ask for partials".
        assert!(!partials_supported(&models, "still-downloading"));
        assert!(!partials_supported(&models, "not-installed"));
        assert!(!partials_supported(&[], ""));
    }
}

/// The current time as ISO-8601 UTC, without a date crate for one string.
fn now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}
