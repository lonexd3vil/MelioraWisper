//! What kind of transcriber a turn is talking to, and how its audio is cut.
//!
//! Two kinds, and the difference decides the whole turn:
//!
//! * **Streaming** engines (Parakeet Realtime, Nemotron Streaming, Apple
//!   speech) decode as audio arrives. The pill can show their words while the
//!   person speaks, through the desktop's streaming route.
//! * **Chunked** engines (whisper.cpp, Phonon, Parakeet Ultra and Redux, the
//!   reply model's own ears, cloud Whisper) take a finished window of a few
//!   seconds and answer it whole. Their words are worked out in the background,
//!   one segment at a time, and shown once the take is complete.
//!
//! Either way the committed transcript comes from the same ordered queue of
//! voice-activity segments (`segments.rs`); the class only decides how long a
//! segment may grow, how long the turn may wait for an answer, and whether a
//! live preview is worth asking for.

use std::time::Duration;

use crate::core::models::SttModel;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineClass {
    Streaming,
    Chunked,
}

/// How a turn cuts and waits for one engine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineProfile {
    pub class: EngineClass,
    /// A segment shorter than this is not cut at a pause; it waits for more
    /// speech (a lone "um" is not worth a request of its own).
    pub min_segment: Duration,
    /// The longest window the engine is fed. A speaker who never pauses is cut
    /// here, at the quietest moment of the last second.
    pub max_segment: Duration,
    /// How long a silence closes a segment.
    pub pause: Duration,
    /// Seconds of work per second of audio, roughly, on this Mac. Used only to
    /// size waits, never to promise a time on screen.
    pub work_per_second: f32,
    /// The least a turn waits for one segment before it calls the engine
    /// stuck: a first request may include loading the model into memory.
    pub floor_wait: Duration,
}

/// The pause that closes a segment: about two seconds, so a breath between
/// clauses stays inside one window and a real stop starts the next.
pub const SEGMENT_PAUSE: Duration = Duration::from_millis(2_000);

impl EngineProfile {
    /// The profile for an engine id, as the desktop names it.
    ///
    /// [streaming] is the desktop's own answer from the model catalog when it
    /// gave one; the id table below is the fallback for a desktop that did not.
    pub fn for_engine(id: &str, streaming: Option<bool>) -> Self {
        let id = id.trim();
        let class = match streaming {
            Some(true) => EngineClass::Streaming,
            Some(false) => EngineClass::Chunked,
            None if is_streaming_id(id) => EngineClass::Streaming,
            None => EngineClass::Chunked,
        };
        let seconds = |s: f32| Duration::from_millis((s * 1_000.0) as u64);
        // Window sizes follow what each model was trained on and how fast it
        // answers here. Whisper's own window is thirty seconds, but a ten
        // second segment keeps one answer from holding up the next; the
        // Parakeet family scores best on windows under ten seconds; a cloud
        // round trip costs more than the decode, so it takes longer windows.
        let (min, max, work, floor) = if class == EngineClass::Streaming {
            (1.0, 8.0, 0.15, 8.0)
        } else if id.starts_with("whisper-cpp") {
            let work = match id.trim_start_matches("whisper-cpp").trim_start_matches('-') {
                "tiny" | "base" => 0.15,
                "small" => 0.3,
                "medium" => 0.6,
                "large" | "large-v3" | "large-v3-turbo" | "turbo" => 0.8,
                _ => 0.4,
            };
            (1.5, 10.0, work, 15.0)
        } else if id.starts_with("cloud-") {
            (2.0, 20.0, 0.5, 20.0)
        } else if id.starts_with("phonon") || id.starts_with("parakeet") {
            (1.0, 9.0, 0.1, 12.0)
        } else {
            // Unknown engines (the reply model's own ears, a future engine)
            // are treated as slow chunked engines: a generous wait never loses
            // words, a short one does.
            (1.5, 10.0, 0.8, 20.0)
        };
        Self {
            class,
            min_segment: seconds(min),
            max_segment: seconds(max),
            pause: SEGMENT_PAUSE,
            work_per_second: work,
            floor_wait: seconds(floor),
        }
    }

    /// The profile for the stored choice, read against the desktop's catalog.
    ///
    /// An empty choice means the desktop's own engine: the row it marks as
    /// selected names it. A choice the catalog does not list still gets a
    /// profile from its id.
    pub fn for_selection(selected: &str, models: &[SttModel]) -> Self {
        let selected = selected.trim();
        let engine = if selected.starts_with("whisper-cpp-") {
            "whisper-cpp"
        } else {
            selected
        };
        let row = if engine.is_empty() {
            models.iter().find(|model| model.selected)
        } else {
            models.iter().find(|model| model.id == engine)
        };
        let id = if selected.is_empty() {
            row.map(|row| row.id.as_str()).unwrap_or("")
        } else {
            selected
        };
        Self::for_engine(id, row.and_then(|row| row.streaming))
    }

    pub fn streams(&self) -> bool {
        self.class == EngineClass::Streaming
    }

    /// How long one segment of [audio] may take before the turn stops
    /// waiting for it: three times the expected work, never under the floor.
    /// The wait restarts whenever any segment lands, so a long take that keeps
    /// making progress is never cut off by a fixed clock.
    pub fn segment_wait(&self, audio: Duration) -> Duration {
        let expected = audio.as_secs_f32() * self.work_per_second * 3.0;
        self.floor_wait
            .max(Duration::from_millis((expected * 1_000.0) as u64))
    }
}

/// The engines that decode while the person speaks, by id, for a desktop whose
/// catalog does not say.
fn is_streaming_id(id: &str) -> bool {
    matches!(
        id,
        "parakeet-eou-320" | "ultra-v2" | "apple-stt" | "nemotron-0.6b-streaming"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, streaming: Option<bool>, selected: bool) -> SttModel {
        SttModel {
            id: id.into(),
            label: id.into(),
            available: true,
            state: "ready".into(),
            progress: 1.0,
            detail: String::new(),
            streaming,
            selected,
        }
    }

    #[test]
    fn the_streaming_engines_are_known_by_id() {
        assert_eq!(
            EngineProfile::for_engine("parakeet-eou-320", None).class,
            EngineClass::Streaming
        );
        assert_eq!(
            EngineProfile::for_engine("apple-stt", None).class,
            EngineClass::Streaming
        );
        for chunked in [
            "whisper-cpp-small",
            "phonon-2",
            "parakeet-ultra",
            "cloud-whisper",
            "",
        ] {
            assert_eq!(
                EngineProfile::for_engine(chunked, None).class,
                EngineClass::Chunked,
                "{chunked}"
            );
        }
    }

    #[test]
    fn the_desktop_catalog_wins_over_the_id_table() {
        assert_eq!(
            EngineProfile::for_engine("phonon-2", Some(true)).class,
            EngineClass::Streaming
        );
        assert_eq!(
            EngineProfile::for_engine("apple-stt", Some(false)).class,
            EngineClass::Chunked
        );
    }

    #[test]
    fn chunked_windows_stay_between_five_and_twenty_seconds() {
        for id in [
            "whisper-cpp-large",
            "phonon-2",
            "parakeet-redux",
            "cloud-whisper-groq",
        ] {
            let profile = EngineProfile::for_engine(id, None);
            assert!(profile.max_segment >= Duration::from_secs(5), "{id}");
            assert!(profile.max_segment <= Duration::from_secs(20), "{id}");
            assert!(profile.min_segment < profile.max_segment, "{id}");
            assert_eq!(profile.pause, SEGMENT_PAUSE);
        }
    }

    #[test]
    fn a_slower_model_is_given_longer_to_answer() {
        let audio = Duration::from_secs(10);
        let tiny = EngineProfile::for_engine("whisper-cpp-tiny", None).segment_wait(audio);
        let large = EngineProfile::for_engine("whisper-cpp-large", None).segment_wait(audio);
        assert!(large > tiny);
        // A short segment still gets the floor, which covers a cold load.
        let short =
            EngineProfile::for_engine("phonon-2", None).segment_wait(Duration::from_millis(500));
        assert_eq!(short, Duration::from_secs(12));
    }

    #[test]
    fn the_desktop_default_is_read_from_the_selected_row() {
        let models = vec![
            row("parakeet-ultra", Some(false), false),
            row("parakeet-eou-320", Some(true), true),
        ];
        assert!(EngineProfile::for_selection("", &models).streams());
        assert!(!EngineProfile::for_selection("parakeet-ultra", &models).streams());
        // A whisper size is the whisper engine's row.
        let whisper = vec![row("whisper-cpp", Some(false), true)];
        let profile = EngineProfile::for_selection("whisper-cpp-large", &whisper);
        assert!(!profile.streams());
        assert!(profile.work_per_second >= 0.8);
    }
}
