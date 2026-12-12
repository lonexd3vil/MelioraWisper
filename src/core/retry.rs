//! How a transcription failure is read, how long to wait before asking again,
//! and what the person is told.
//!
//! Every request a turn makes goes through one [`RateGate`]: when the desktop
//! says "too many requests, retry in N seconds", nothing for that turn asks
//! again before N seconds are up — not the segment that was refused, not the
//! live preview, not the next segment. Asking anyway only spends the next
//! minute's budget and fills the log with the same refusal.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::core::bridge::{gate_refusal, BridgeError};

/// What a failed request means for the segment that made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The desktop's per-minute budget is spent. Wait, then ask again.
    RateLimited { wait: Option<Duration> },
    /// The engine is still loading or downloading its weights. Watch its state
    /// until it is ready, then ask again; this is not a failure to count.
    Preparing { wait: Option<Duration> },
    /// The desktop is there but the answer did not come inside the time this
    /// request was given: a slow Mac, or a long segment on a big model. The
    /// next try is given longer, not asked again at once.
    TimedOut,
    /// A hiccup worth another try: a timeout, a 5xx, the desktop restarting.
    Transient,
    /// The chosen engine cannot run (failed to load, unknown, removed). Ask
    /// the desktop's own engine instead.
    EngineUnavailable,
    /// No amount of asking changes this: signed out, no plan, refused access.
    /// The sentence is already the one to show.
    Refused(String),
}

impl Failure {
    pub fn of(error: &BridgeError) -> Self {
        let code = error.code();
        // The pill has room for about three short lines, so the account
        // states get the short form of the shared sentence.
        match code.trim() {
            "sign_in_required" => {
                return Self::Refused(
                    "Meliora Desktop is signed out. Sign in there, then dictate again.".into(),
                )
            }
            "entitlement_required" => {
                return Self::Refused(
                    "Your plan does not include extensions. Upgrade in Meliora Desktop.".into(),
                )
            }
            _ => {}
        }
        if let Some(sentence) = gate_refusal(code) {
            return Self::Refused(sentence.to_string());
        }
        match error {
            BridgeError::Http { status, .. } => match (*status, code) {
                (_, "model_preparing") => Self::Preparing {
                    wait: error.retry_after(),
                },
                (_, "model_failed") => Self::EngineUnavailable,
                (429, _) | (_, "rate_limited") => Self::RateLimited {
                    wait: error.retry_after(),
                },
                (401..=403, _) => Self::Refused(error.message()),
                // The transcription route says 400 for an engine it does not
                // know or cannot run with this build.
                (400 | 404 | 422, _) => Self::EngineUnavailable,
                _ => Self::Transient,
            },
            // A desktop that is closed or restarting comes back; a protocol
            // mismatch does not.
            BridgeError::TimedOut(_) => Self::TimedOut,
            BridgeError::NotRunning(_) => Self::Transient,
            BridgeError::Protocol(message) => Self::Refused(message.clone()),
            BridgeError::Malformed(_) => Self::Transient,
        }
    }

    /// Whether this failure should be counted against the segment's tries.
    pub fn counts(&self) -> bool {
        matches!(
            self,
            Self::Transient | Self::TimedOut | Self::RateLimited { .. }
        )
    }
}

/// Exponential backoff with full jitter, capped, and never shorter than what
/// the server asked for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Backoff {
    pub base: Duration,
    pub cap: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            base: Duration::from_millis(400),
            cap: Duration::from_secs(12),
        }
    }
}

impl Backoff {
    /// The wait before try number [attempt] (1 is the first retry). [unit] is
    /// a value in 0..1 that picks the jittered point; the server's
    /// [retry_after] is a floor, plus a little jitter so two waiting segments
    /// do not land in the same instant.
    pub fn delay(&self, attempt: u32, retry_after: Option<Duration>, unit: f32) -> Duration {
        let unit = unit.clamp(0.0, 1.0);
        let shift = attempt.saturating_sub(1).min(16);
        let ceiling = self.base.saturating_mul(1u32 << shift).min(self.cap);
        // Full jitter keeps the lower half too, but never below a tenth of
        // the step, so a retry is never an immediate hammer.
        let jittered = ceiling.mul_f32(0.1 + 0.9 * unit);
        match retry_after {
            Some(asked) => asked + Duration::from_millis((unit * 250.0) as u64),
            None => jittered,
        }
    }
}

/// A tiny xorshift for jitter: no crate, and seedable for tests.
#[derive(Debug, Clone)]
pub struct Jitter(u64);

impl Jitter {
    pub fn seeded(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub fn from_clock() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9);
        Self::seeded(nanos ^ 0x2545_F491_4F6C_DD1D)
    }

    /// A value in 0..1.
    pub fn unit(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// The one "not before" instant every request of a turn respects.
#[derive(Debug, Default)]
pub struct RateGate {
    until: Mutex<Option<Instant>>,
}

impl RateGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hold every request until [at]. A later instant wins; an earlier one
    /// never shortens a wait already asked for.
    pub fn hold_until(&self, at: Instant) {
        let mut until = self.until.lock().unwrap_or_else(|e| e.into_inner());
        if until.is_none_or(|current| at > current) {
            *until = Some(at);
        }
    }

    /// How long a request has to wait now; zero when it may go.
    pub fn wait(&self, now: Instant) -> Duration {
        self.until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|at| at.saturating_duration_since(now))
            .unwrap_or_default()
    }

    pub fn open(&self, now: Instant) -> bool {
        self.wait(now).is_zero()
    }
}

/// The sentence the pill shows for a failure the turn could not get past, in
/// words a person can act on. Never an HTTP status, never an engine id.
pub fn plain_message(failure: &Failure) -> String {
    match failure {
        Failure::Refused(sentence) => sentence.clone(),
        Failure::RateLimited { .. } => {
            "Meliora Desktop is busy with other requests. Your recording is kept — try again in a moment."
                .into()
        }
        Failure::TimedOut => {
            "This Mac is taking a long time to write your words. Your recording is kept — try again."
                .into()
        }
        Failure::Preparing { .. } => {
            "The speech model is still getting ready. Your recording is kept — try again when it is ready."
                .into()
        }
        Failure::EngineUnavailable => {
            "The chosen speech model is not available. Pick another in Meliora → Models, then try again."
                .into()
        }
        Failure::Transient => {
            "Meliora Desktop did not answer. Your recording is kept — try again.".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http(status: u16, code: &str, retry_after: Option<u64>) -> BridgeError {
        BridgeError::Http {
            status,
            code: code.into(),
            message: "words".into(),
            retry_after,
        }
    }

    #[test]
    fn failures_are_read_by_code_before_status() {
        assert_eq!(
            Failure::of(&http(429, "rate_limited", Some(9))),
            Failure::RateLimited {
                wait: Some(Duration::from_secs(9))
            }
        );
        assert_eq!(
            Failure::of(&http(503, "model_preparing", Some(2))),
            Failure::Preparing {
                wait: Some(Duration::from_secs(2))
            }
        );
        assert_eq!(
            Failure::of(&BridgeError::TimedOut("slow".into())),
            Failure::TimedOut
        );
        assert_eq!(
            Failure::of(&http(502, "model_failed", None)),
            Failure::EngineUnavailable
        );
        assert_eq!(Failure::of(&http(503, "", None)), Failure::Transient);
        assert!(matches!(
            Failure::of(&http(401, "sign_in_required", None)),
            Failure::Refused(sentence) if sentence.contains("signed out")
        ));
        assert_eq!(
            Failure::of(&BridgeError::NotRunning("closed".into())),
            Failure::Transient
        );
    }

    #[test]
    fn preparing_and_engine_switches_do_not_spend_tries() {
        assert!(!Failure::Preparing { wait: None }.counts());
        assert!(Failure::TimedOut.counts());
        assert!(!Failure::EngineUnavailable.counts());
        assert!(Failure::Transient.counts());
    }

    #[test]
    fn backoff_grows_and_stops_at_the_cap() {
        let backoff = Backoff::default();
        let top = |attempt| backoff.delay(attempt, None, 1.0);
        assert_eq!(top(1), Duration::from_millis(400));
        assert_eq!(top(2), Duration::from_millis(800));
        assert_eq!(top(3), Duration::from_millis(1_600));
        assert_eq!(top(10), Duration::from_secs(12));
        assert_eq!(top(40), Duration::from_secs(12));
    }

    #[test]
    fn jitter_stays_inside_the_step_and_never_reaches_zero() {
        let backoff = Backoff::default();
        let mut jitter = Jitter::seeded(42);
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..200 {
            let unit = jitter.unit();
            assert!((0.0..1.0).contains(&unit));
            let delay = backoff.delay(3, None, unit);
            assert!(delay >= Duration::from_millis(160));
            assert!(delay <= Duration::from_millis(1_600));
            seen.insert(delay.as_millis());
        }
        assert!(seen.len() > 50, "jitter spreads the retries");
    }

    #[test]
    fn retry_after_is_honoured_as_a_floor() {
        let backoff = Backoff::default();
        let asked = Some(Duration::from_secs(20));
        for unit in [0.0, 0.5, 1.0] {
            let delay = backoff.delay(1, asked, unit);
            assert!(delay >= Duration::from_secs(20));
            assert!(delay <= Duration::from_millis(20_250));
        }
    }

    #[test]
    fn the_gate_holds_everyone_until_the_latest_instant() {
        let gate = RateGate::new();
        let now = Instant::now();
        assert!(gate.open(now));
        gate.hold_until(now + Duration::from_secs(5));
        gate.hold_until(now + Duration::from_secs(2));
        assert_eq!(gate.wait(now), Duration::from_secs(5));
        assert!(gate.open(now + Duration::from_secs(5)));
    }

    #[test]
    fn messages_are_plain_words() {
        for failure in [
            Failure::RateLimited { wait: None },
            Failure::Preparing { wait: None },
            Failure::EngineUnavailable,
            Failure::Transient,
        ] {
            let text = plain_message(&failure);
            assert!(!text.contains("HTTP"));
            assert!(!text.contains("429"));
            assert!(!text.contains("_"));
        }
    }
}
