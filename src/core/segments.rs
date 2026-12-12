//! The ordered queue of segments a turn transcribes in the background.
//!
//! Segments are pushed as the microphone closes them. One worker takes them in
//! order, so results can only ever arrive in the order they were spoken; the
//! text of a turn is the results joined in that order. Nothing leaves the
//! queue until its text is safe:
//!
//! * the audio of a segment is kept until the text for it is stored, and kept
//!   for good when the segment fails, so a later "try again" has it;
//! * a rate limit holds the whole queue until the desktop's `Retry-After`;
//! * a model that is still preparing is waited for, not counted as a failure;
//! * a transient failure is retried with jittered backoff, a few times;
//! * an engine that cannot run is replaced by the desktop's own choice.
//!
//! Done does not wait on a clock: [`SegmentQueue::drain`] returns when every
//! segment has an answer, and gives up only when no segment has made progress
//! for the longest wait the engine's profile allows.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::core::bridge::BridgeError;
use crate::core::engines::EngineProfile;
use crate::core::retry::{plain_message, Backoff, Failure, Jitter, RateGate};

/// Tries a segment gets for transient failures before it is parked.
pub const MAX_TRIES: u32 = 4;
/// Timeouts a segment gets, each with twice the time of the last.
pub const MAX_TIMEOUTS: u32 = 3;
/// How long a preparing model is waited for in all, per segment.
pub const PREPARE_BUDGET: Duration = Duration::from_secs(15 * 60);
/// How often a preparing model is asked again.
pub const PREPARE_POLL: Duration = Duration::from_millis(1_500);

/// What the queue asks of the desktop. A trait so the ordering, backoff and
/// drain rules are tested without a socket.
pub trait Transcriber: Send + Sync {
    /// [timeout] is how long this one request may take: the queue sizes it from
    /// the audio, the engine, and how fast this Mac has actually been.
    fn transcribe(
        &self,
        wav: &[u8],
        model: Option<&str>,
        timeout: Duration,
    ) -> Result<String, BridgeError>;
}

/// The longest any single request is given, however slow the machine.
pub const REQUEST_CEILING: Duration = Duration::from_secs(10 * 60);
/// The least, which also covers loading a cold model.
pub const REQUEST_FLOOR: Duration = Duration::from_secs(30);

/// Seconds of work per second of audio, as this Mac has really done it: a
/// smoothed average of finished segments, `None` until one finishes. Shared, so
/// a second queue for the same turn starts from what the first one learned.
pub type Speed = Arc<Mutex<Option<f32>>>;

/// What the pill should say about the queue right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Segments are being worked on in the background.
    Working { pending: usize },
    /// The speech model is getting ready.
    Preparing,
    /// The desktop asked for a pause; the queue is waiting it out.
    Waiting { seconds: u64 },
    /// The chosen model could not run, so the desktop's own is used.
    FellBack,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    Queued,
    InFlight,
    Done(String),
    /// Parked with a sentence for the person; the audio is still held.
    Failed(String),
}

struct Entry {
    wav: Vec<u8>,
    seconds: f32,
    slot: Slot,
}

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    /// No more segments will be pushed.
    closed: bool,
    /// Bumped whenever any segment changes, so a drain can tell progress.
    progress: u64,
    /// Stop everything (the turn was cancelled).
    cancelled: bool,
    /// The first sentence a refused request produced; it ends the queue.
    refused: Option<String>,
}

/// What a drained queue hands back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drained {
    /// The finished segments joined in spoken order.
    pub texts: Vec<String>,
    /// Indexes of the segments with no text, and the sentence for the first.
    pub failed: Vec<usize>,
    pub message: Option<String>,
    /// The drain gave up because nothing progressed.
    pub stalled: bool,
    /// A refusal (signed out, no plan) ended the queue; asking again cannot help.
    pub refused: bool,
}

impl Drained {
    pub fn complete(&self) -> bool {
        self.failed.is_empty() && !self.stalled
    }
}

pub struct QueueConfig {
    pub profile: EngineProfile,
    /// The engine asked for; `None` is the desktop's own choice.
    pub model: Option<String>,
    pub backoff: Backoff,
    /// What is known about how fast this Mac transcribes.
    pub speed: Speed,
    /// Sleeps; replaced by a recorder in tests.
    pub sleep: Arc<dyn Fn(Duration) + Send + Sync>,
    pub on_status: Arc<dyn Fn(Status) + Send + Sync>,
    pub on_text: Arc<dyn Fn(Vec<String>) + Send + Sync>,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    gate: RateGate,
    observed: Speed,
}

pub struct SegmentQueue {
    shared: Arc<Shared>,
    profile: EngineProfile,
}

impl SegmentQueue {
    pub fn start(config: QueueConfig, transcriber: Arc<dyn Transcriber>) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            gate: RateGate::new(),
            observed: Arc::clone(&config.speed),
        });
        let profile = config.profile;
        let worker = Arc::clone(&shared);
        std::thread::spawn(move || run(worker, config, transcriber));
        Self { shared, profile }
    }

    /// Add the next segment, in spoken order. Returns its index.
    pub fn push(&self, wav: Vec<u8>, seconds: f32) -> usize {
        let mut state = lock(&self.shared.state);
        state.entries.push(Entry {
            wav,
            seconds,
            slot: Slot::Queued,
        });
        state.progress += 1;
        self.shared.changed.notify_all();
        state.entries.len() - 1
    }

    /// How many segments have been pushed in all.
    pub fn len(&self) -> usize {
        lock(&self.shared.state).entries.len()
    }

    /// Segments that have no answer yet (queued or being transcribed).
    pub fn pending(&self) -> usize {
        lock(&self.shared.state)
            .entries
            .iter()
            .filter(|e| matches!(e.slot, Slot::Queued | Slot::InFlight))
            .count()
    }

    /// The text of the finished segments before the first unfinished one.
    pub fn running_text(&self) -> Vec<String> {
        collect_prefix(&lock(&self.shared.state))
    }

    pub fn cancel(&self) {
        let mut state = lock(&self.shared.state);
        state.cancelled = true;
        state.progress += 1;
        self.shared.changed.notify_all();
    }

    /// Put a parked segment back in line (the person asked to try again).
    pub fn retry_failed(&self) -> usize {
        let mut state = lock(&self.shared.state);
        let mut count = 0;
        for entry in state.entries.iter_mut() {
            if matches!(entry.slot, Slot::Failed(_)) {
                entry.slot = Slot::Queued;
                count += 1;
            }
        }
        state.refused = None;
        state.progress += 1;
        self.shared.changed.notify_all();
        count
    }

    /// Close the queue and wait until every segment has an answer.
    ///
    /// This is what Done does: the processing state stays up for exactly as
    /// long as this call does. It stops waiting only when the queue is empty
    /// of work, or when nothing at all has moved for the profile's wait for
    /// the audio still outstanding.
    pub fn drain(&self) -> Drained {
        let mut state = lock(&self.shared.state);
        state.closed = true;
        self.shared.changed.notify_all();
        let mut last_progress = state.progress;
        let mut last_move = Instant::now();
        loop {
            let open = state
                .entries
                .iter()
                .any(|e| matches!(e.slot, Slot::Queued | Slot::InFlight));
            if !open || state.cancelled || state.refused.is_some() {
                break;
            }
            let outstanding = state
                .entries
                .iter()
                .filter(|e| matches!(e.slot, Slot::Queued | Slot::InFlight))
                .map(|e| e.seconds)
                .sum::<f32>();
            let allowed = self
                .shared
                .allowance(&self.profile, Duration::from_secs_f32(outstanding.max(0.0)));
            let waited = last_move.elapsed();
            if waited >= allowed {
                return summarize(&state, true);
            }
            let (next, _) = self
                .shared
                .changed
                .wait_timeout(state, (allowed - waited).min(Duration::from_millis(200)))
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            if state.progress != last_progress {
                last_progress = state.progress;
                last_move = Instant::now();
            }
        }
        summarize(&state, false)
    }

    /// The audio of every parked segment, in order, for a later retry or for
    /// transcribing the whole take in one request.
    pub fn parked_audio(&self) -> Vec<(usize, Vec<u8>)> {
        lock(&self.shared.state)
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| matches!(e.slot, Slot::Failed(_) | Slot::Queued | Slot::InFlight))
            .map(|(i, e)| (i, e.wav.clone()))
            .collect()
    }
}

impl Drop for SegmentQueue {
    fn drop(&mut self) {
        // The worker lives for the queue's lifetime so a parked segment can
        // be tried again after Done; dropping the queue ends it.
        self.cancel();
    }
}

impl Shared {
    /// How long [audio] may take: the profile's estimate, or three times what
    /// this Mac has measured for itself, whichever is longer. A slow machine
    /// is waited for in proportion; a fast one keeps the short wait.
    fn allowance(&self, profile: &EngineProfile, audio: Duration) -> Duration {
        let estimate = profile.segment_wait(audio);
        match *lock(&self.observed) {
            Some(ratio) => estimate.max(Duration::from_secs_f32(
                (audio.as_secs_f32() * ratio * 3.0).min(REQUEST_CEILING.as_secs_f32()),
            )),
            None => estimate,
        }
    }

    /// Fold one finished segment into the measured speed.
    fn observe(&self, audio_seconds: f32, took: Duration) {
        if audio_seconds < 0.5 {
            return;
        }
        let ratio = took.as_secs_f32() / audio_seconds;
        let mut observed = lock(&self.observed);
        *observed = Some(match *observed {
            // Slower sticks: a Mac that just got slow is believed at once,
            // one that got fast is believed gradually.
            Some(old) if ratio < old => old * 0.7 + ratio * 0.3,
            _ => ratio,
        });
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn collect_prefix(state: &State) -> Vec<String> {
    state
        .entries
        .iter()
        .map_while(|e| match &e.slot {
            Slot::Done(text) => Some(text.clone()),
            _ => None,
        })
        .filter(|t| !t.trim().is_empty())
        .collect()
}

fn summarize(state: &State, stalled: bool) -> Drained {
    let mut texts = Vec::new();
    let mut failed = Vec::new();
    let mut message = state.refused.clone();
    for (index, entry) in state.entries.iter().enumerate() {
        match &entry.slot {
            Slot::Done(text) => {
                if !text.trim().is_empty() {
                    texts.push(text.trim().to_string());
                }
            }
            Slot::Failed(sentence) => {
                failed.push(index);
                message.get_or_insert_with(|| sentence.clone());
            }
            Slot::Queued | Slot::InFlight => failed.push(index),
        }
    }
    Drained {
        texts,
        failed,
        message,
        stalled,
        refused: state.refused.is_some(),
    }
}

fn run(shared: Arc<Shared>, config: QueueConfig, transcriber: Arc<dyn Transcriber>) {
    let mut jitter = Jitter::from_clock();
    let mut model = config.model.clone();
    loop {
        // Take the next queued segment in order.
        let (index, wav, seconds) = {
            let mut state = lock(&shared.state);
            loop {
                if state.cancelled {
                    return;
                }
                if let Some(index) = state
                    .entries
                    .iter()
                    .position(|e| matches!(e.slot, Slot::Queued))
                {
                    state.entries[index].slot = Slot::InFlight;
                    let pending = state
                        .entries
                        .iter()
                        .filter(|e| matches!(e.slot, Slot::Queued | Slot::InFlight))
                        .count();
                    let wav = state.entries[index].wav.clone();
                    let seconds = state.entries[index].seconds;
                    drop(state);
                    (config.on_status)(Status::Working { pending });
                    break (index, wav, seconds);
                }
                state = shared
                    .changed
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        };

        let outcome = attempt(
            &shared,
            &config,
            transcriber.as_ref(),
            &wav,
            seconds,
            &mut model,
            &mut jitter,
        );
        let mut state = lock(&shared.state);
        if state.cancelled {
            return;
        }
        match outcome {
            Ok(text) => {
                // The text is safe: the audio can go.
                state.entries[index].slot = Slot::Done(text);
                state.entries[index].wav = Vec::new();
            }
            Err(sentence) => {
                state.entries[index].slot = Slot::Failed(sentence.clone());
                if sentence.contains("signed out") || sentence.contains("plan does not") {
                    state.refused = Some(sentence);
                }
            }
        }
        state.progress += 1;
        let running = collect_prefix(&state);
        drop(state);
        shared.changed.notify_all();
        (config.on_text)(running);
    }
}

/// One segment, through the whole error layer. `Err` is a sentence for the
/// person; the audio stays with the caller's entry.
fn attempt(
    shared: &Shared,
    config: &QueueConfig,
    transcriber: &dyn Transcriber,
    wav: &[u8],
    seconds: f32,
    model: &mut Option<String>,
    jitter: &mut Jitter,
) -> Result<String, String> {
    let mut tries = 0u32;
    // Each timeout doubles the time the next try is given.
    let mut growth = 1u32;
    let mut preparing_since: Option<Instant> = None;
    let mut fell_back = false;
    loop {
        if lock(&shared.state).cancelled {
            return Err(String::new());
        }
        let wait = shared.gate.wait(Instant::now());
        if !wait.is_zero() {
            (config.on_status)(Status::Waiting {
                seconds: wait.as_secs().max(1),
            });
            (config.sleep)(wait);
            continue;
        }
        let timeout = shared
            .allowance(&config.profile, Duration::from_secs_f32(seconds.max(0.0)))
            .clamp(REQUEST_FLOOR, REQUEST_CEILING)
            .saturating_mul(growth)
            .min(REQUEST_CEILING);
        let asked = Instant::now();
        match transcriber.transcribe(wav, model.as_deref(), timeout) {
            Ok(text) => {
                shared.observe(seconds, asked.elapsed());
                return Ok(text.trim().to_string());
            }
            Err(error) => {
                let failure = Failure::of(&error);
                match &failure {
                    Failure::Refused(sentence) => return Err(sentence.clone()),
                    Failure::Preparing { wait } => {
                        (config.on_status)(Status::Preparing);
                        let since = *preparing_since.get_or_insert_with(Instant::now);
                        if since.elapsed() > PREPARE_BUDGET {
                            return Err(plain_message(&failure));
                        }
                        // The desktop says when to look again; between one
                        // and ten seconds, so a silly number cannot stall
                        // the queue or hammer the desktop.
                        let poll = wait
                            .map(|asked| {
                                asked.clamp(Duration::from_secs(1), Duration::from_secs(10))
                            })
                            .unwrap_or(PREPARE_POLL);
                        (config.sleep)(poll);
                    }
                    Failure::TimedOut => {
                        // It answered nothing in the time given: it may still
                        // be working. Give the next try twice as long.
                        tries += 1;
                        if tries >= MAX_TIMEOUTS {
                            return Err(plain_message(&failure));
                        }
                        growth = growth.saturating_mul(2);
                    }
                    Failure::EngineUnavailable => {
                        if model.is_some() && !fell_back {
                            // The desktop's own engine, for this and every
                            // later segment of the turn.
                            *model = None;
                            fell_back = true;
                            (config.on_status)(Status::FellBack);
                        } else {
                            return Err(plain_message(&failure));
                        }
                    }
                    Failure::RateLimited { wait } => {
                        tries += 1;
                        if tries > MAX_TRIES + 2 {
                            return Err(plain_message(&failure));
                        }
                        let delay = config.backoff.delay(tries, *wait, jitter.unit());
                        shared.gate.hold_until(Instant::now() + delay);
                    }
                    Failure::Transient => {
                        tries += 1;
                        if tries >= MAX_TRIES {
                            return Err(plain_message(&failure));
                        }
                        let delay = config.backoff.delay(tries, None, jitter.unit());
                        shared.gate.hold_until(Instant::now() + delay);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Answers from a script, keyed by the first byte of the audio so a test
    /// can name a segment.
    struct Script {
        answers: Mutex<std::collections::HashMap<u8, VecDeque<Result<String, BridgeError>>>>,
        delays: std::collections::HashMap<u8, Duration>,
        calls: Mutex<Vec<(u8, Option<String>)>>,
        timeouts: Mutex<Vec<Duration>>,
    }

    impl Script {
        fn new() -> Self {
            Self {
                answers: Mutex::default(),
                delays: Default::default(),
                calls: Mutex::default(),
                timeouts: Mutex::default(),
            }
        }
        fn say(self, id: u8, answers: Vec<Result<String, BridgeError>>) -> Self {
            self.answers.lock().unwrap().insert(id, answers.into());
            self
        }
        fn slow(mut self, id: u8, delay: Duration) -> Self {
            self.delays.insert(id, delay);
            self
        }
    }

    impl Transcriber for Script {
        fn transcribe(
            &self,
            wav: &[u8],
            model: Option<&str>,
            timeout: Duration,
        ) -> Result<String, BridgeError> {
            let id = wav[0];
            self.timeouts.lock().unwrap().push(timeout);
            self.calls
                .lock()
                .unwrap()
                .push((id, model.map(str::to_string)));
            if let Some(delay) = self.delays.get(&id) {
                std::thread::sleep(*delay);
            }
            self.answers
                .lock()
                .unwrap()
                .get_mut(&id)
                .and_then(|queue| queue.pop_front())
                .unwrap_or_else(|| Ok(format!("segment {id}")))
        }
    }

    fn http(status: u16, code: &str, retry_after: Option<u64>) -> BridgeError {
        BridgeError::Http {
            status,
            code: code.into(),
            message: "m".into(),
            retry_after,
        }
    }

    struct Rig {
        queue: SegmentQueue,
        sleeps: Arc<Mutex<Vec<Duration>>>,
        statuses: Arc<Mutex<Vec<Status>>>,
    }

    fn rig(script: Script, model: Option<&str>) -> (Rig, Arc<Script>) {
        rig_at(script, model, Speed::default())
    }

    fn rig_at(script: Script, model: Option<&str>, speed: Speed) -> (Rig, Arc<Script>) {
        let script = Arc::new(script);
        let sleeps: Arc<Mutex<Vec<Duration>>> = Arc::default();
        let statuses: Arc<Mutex<Vec<Status>>> = Arc::default();
        let (s, st) = (Arc::clone(&sleeps), Arc::clone(&statuses));
        let queue = SegmentQueue::start(
            QueueConfig {
                profile: EngineProfile::for_engine("phonon-2", Some(false)),
                model: model.map(str::to_string),
                backoff: Backoff {
                    base: Duration::from_millis(1),
                    cap: Duration::from_millis(4),
                },
                speed,
                // A recorded sleep that really yields a moment, so the gate's
                // instants pass without the test waiting seconds.
                sleep: Arc::new(move |d| {
                    s.lock().unwrap().push(d);
                    std::thread::sleep(Duration::from_millis(2));
                }),
                on_status: Arc::new(move |status| st.lock().unwrap().push(status)),
                on_text: Arc::new(|_| {}),
            },
            script.clone(),
        );
        (
            Rig {
                queue,
                sleeps,
                statuses,
            },
            script,
        )
    }

    #[test]
    fn results_join_in_spoken_order_whatever_each_one_takes() {
        let script = Script::new()
            .slow(1, Duration::from_millis(60))
            .slow(2, Duration::from_millis(5))
            .slow(3, Duration::from_millis(30));
        let (rig, _) = rig(script, None);
        for id in 1..=3u8 {
            rig.queue.push(vec![id], 2.0);
        }
        let drained = rig.queue.drain();
        assert!(drained.complete());
        assert_eq!(drained.texts, vec!["segment 1", "segment 2", "segment 3"]);
    }

    #[test]
    fn done_waits_for_a_segment_still_in_flight() {
        let script = Script::new().slow(1, Duration::from_millis(400));
        let (rig, _) = rig(script, None);
        rig.queue.push(vec![1], 5.0);
        rig.queue.push(vec![2], 5.0);
        let started = Instant::now();
        assert_eq!(rig.queue.pending(), 2);
        let drained = rig.queue.drain();
        assert!(started.elapsed() >= Duration::from_millis(400));
        assert_eq!(rig.queue.pending(), 0);
        assert_eq!(drained.texts, vec!["segment 1", "segment 2"]);
    }

    #[test]
    fn a_rate_limit_is_waited_out_not_hammered() {
        let script = Script::new().say(
            1,
            vec![Err(http(429, "rate_limited", Some(3))), Ok("hello".into())],
        );
        let (rig, script) = rig(script, None);
        rig.queue.push(vec![1], 2.0);
        let drained = rig.queue.drain();
        assert_eq!(drained.texts, vec!["hello"]);
        // One refused call, one answered call; nothing in between.
        assert_eq!(script.calls.lock().unwrap().len(), 2);
        assert!(rig
            .sleeps
            .lock()
            .unwrap()
            .iter()
            .any(|d| *d >= Duration::from_secs(3)));
    }

    #[test]
    fn a_preparing_model_is_watched_not_failed() {
        let mut answers = vec![Err(http(503, "model_preparing", None)); 6];
        answers.push(Ok("ready now".into()));
        let (rig, _) = rig(Script::new().say(1, answers), Some("phonon-2"));
        rig.queue.push(vec![1], 2.0);
        let drained = rig.queue.drain();
        assert!(drained.complete());
        assert_eq!(drained.texts, vec!["ready now"]);
        assert!(rig.statuses.lock().unwrap().contains(&Status::Preparing));
    }

    #[test]
    fn transient_failures_retry_then_park_with_the_audio_kept() {
        let answers = vec![Err(http(503, "", None)); 10];
        let (rig, _) = rig(Script::new().say(1, answers), None);
        rig.queue.push(vec![1], 2.0);
        rig.queue.push(vec![2], 2.0);
        let drained = rig.queue.drain();
        assert_eq!(drained.failed, vec![0]);
        assert!(drained.message.unwrap().contains("recording is kept"));
        // The second segment still got its text, and the first keeps audio.
        assert_eq!(drained.texts, vec!["segment 2"]);
        assert_eq!(rig.queue.parked_audio().len(), 1);
        assert_eq!(rig.queue.parked_audio()[0].0, 0);
    }

    #[test]
    fn a_parked_segment_can_be_tried_again() {
        let mut answers = vec![Err(http(503, "", None)); 4];
        answers.push(Ok("second chance".into()));
        let (rig, _) = rig(Script::new().say(1, answers), None);
        rig.queue.push(vec![1], 2.0);
        assert_eq!(rig.queue.drain().failed, vec![0]);
        assert_eq!(rig.queue.retry_failed(), 1);
        let drained = rig.queue.drain();
        assert!(drained.complete());
        assert_eq!(drained.texts, vec!["second chance"]);
    }

    #[test]
    fn an_engine_that_cannot_run_falls_back_to_the_desktops_own() {
        let script = Script::new().say(1, vec![Err(http(502, "model_failed", None))]);
        let (rig, script) = rig(script, Some("phonon-2"));
        rig.queue.push(vec![1], 2.0);
        rig.queue.push(vec![2], 2.0);
        let drained = rig.queue.drain();
        assert!(drained.complete());
        let calls = script.calls.lock().unwrap().clone();
        assert_eq!(calls[0], (1, Some("phonon-2".into())));
        assert_eq!(calls[1], (1, None));
        assert_eq!(calls[2], (2, None), "later segments keep the fallback");
        assert!(rig.statuses.lock().unwrap().contains(&Status::FellBack));
    }

    #[test]
    fn a_signed_out_desktop_ends_the_queue_with_one_sentence() {
        let answers = vec![Err(http(401, "sign_in_required", None))];
        let (rig, script) = rig(Script::new().say(1, answers), None);
        rig.queue.push(vec![1], 2.0);
        rig.queue.push(vec![2], 2.0);
        let drained = rig.queue.drain();
        assert!(!drained.complete());
        assert!(drained.message.unwrap().contains("signed out"));
        assert!(script.calls.lock().unwrap().len() <= 2);
    }

    #[test]
    fn a_silent_segment_that_answers_nothing_adds_no_words() {
        let script = Script::new().say(2, vec![Ok("  ".into())]);
        let (rig, _) = rig(script, None);
        for id in 1..=3u8 {
            rig.queue.push(vec![id], 2.0);
        }
        let drained = rig.queue.drain();
        assert_eq!(drained.texts, vec!["segment 1", "segment 3"]);
    }

    #[test]
    fn a_slow_answer_is_given_twice_as_long_the_next_time() {
        let timed_out = || BridgeError::TimedOut("slow".into());
        let script = Script::new().say(
            1,
            vec![Err(timed_out()), Err(timed_out()), Ok("late".into())],
        );
        let (rig, script) = rig(script, None);
        rig.queue.push(vec![1], 4.0);
        let drained = rig.queue.drain();
        assert_eq!(drained.texts, vec!["late"]);
        let given = script.timeouts.lock().unwrap().clone();
        assert_eq!(given.len(), 3);
        assert_eq!(given[1], given[0] * 2);
        assert_eq!(given[2], given[0] * 4);
    }

    #[test]
    fn a_machine_that_never_answers_in_time_is_told_so_plainly() {
        let answers = vec![Err(BridgeError::TimedOut("slow".into())); 6];
        let (rig, _) = rig(Script::new().say(1, answers), None);
        rig.queue.push(vec![1], 4.0);
        let drained = rig.queue.drain();
        assert_eq!(drained.failed, vec![0]);
        assert!(drained.message.unwrap().contains("taking a long time"));
        assert_eq!(rig.queue.parked_audio().len(), 1, "the audio is kept");
    }

    #[test]
    fn a_slow_mac_is_waited_for_in_proportion_to_how_slow_it_is() {
        let shared = Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
            gate: RateGate::new(),
            observed: Speed::default(),
        };
        let profile = EngineProfile::for_engine("whisper-cpp-large", Some(false));
        let audio = Duration::from_secs(10);
        let before = shared.allowance(&profile, audio);
        // Ten seconds of speech took forty seconds to decode.
        shared.observe(10.0, Duration::from_secs(40));
        let slow = shared.allowance(&profile, audio);
        assert!(slow > before);
        assert!(slow >= Duration::from_secs(120));
        // A later fast answer eases the estimate, but not all at once.
        shared.observe(10.0, Duration::from_secs(5));
        let eased = shared.allowance(&profile, audio);
        assert!(eased < slow);
        assert!(eased > before);
        // Nothing is ever allowed past the ceiling.
        shared.observe(10.0, Duration::from_secs(100_000));
        assert!(shared.allowance(&profile, audio) <= REQUEST_CEILING);
    }

    #[test]
    fn the_desktops_preparing_hint_sets_the_poll() {
        let mut answers = vec![Err(http(503, "model_preparing", Some(2))); 2];
        answers.push(Ok("ready".into()));
        let (rig, _) = rig(Script::new().say(1, answers), Some("phonon-2"));
        rig.queue.push(vec![1], 2.0);
        assert!(rig.queue.drain().complete());
        let sleeps = rig.sleeps.lock().unwrap().clone();
        assert_eq!(
            sleeps
                .iter()
                .filter(|d| **d == Duration::from_secs(2))
                .count(),
            2
        );
    }

    #[test]
    fn a_silly_hint_cannot_stall_or_hammer_the_queue() {
        let mut answers = vec![
            Err(http(503, "model_preparing", Some(0))),
            Err(http(503, "model_preparing", Some(3_600))),
        ];
        answers.push(Ok("ready".into()));
        let (rig, _) = rig(Script::new().say(1, answers), Some("phonon-2"));
        rig.queue.push(vec![1], 2.0);
        assert!(rig.queue.drain().complete());
        let sleeps = rig.sleeps.lock().unwrap().clone();
        assert!(sleeps.contains(&Duration::from_secs(1)));
        assert!(sleeps.contains(&Duration::from_secs(10)));
    }

    #[test]
    fn a_second_queue_starts_from_the_speed_the_first_one_measured() {
        let speed = Speed::default();
        let slow = Script::new().slow(1, Duration::from_millis(120));
        let (first, _) = rig_at(slow, None, Arc::clone(&speed));
        // Half a second of audio that took a while: this Mac is now known.
        first.queue.push(vec![1], 0.5);
        assert!(first.queue.drain().complete());
        let measured = speed.lock().unwrap().expect("a speed was measured");
        assert!(measured > 0.2);

        // A whole-take queue given the same gauge allows for it: ten minutes of
        // speech on this Mac gets far longer than the engine estimate.
        let (second, script) = rig_at(Script::new(), None, speed);
        second.queue.push(vec![2], 600.0);
        assert!(second.queue.drain().complete());
        let (fresh, unknown) = rig(Script::new(), None);
        fresh.queue.push(vec![2], 600.0);
        assert!(fresh.queue.drain().complete());
        assert!(script.timeouts.lock().unwrap()[0] > unknown.timeouts.lock().unwrap()[0]);
    }
}
