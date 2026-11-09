//! The dictation turn: idle → listening → polishing → done.
//!
//! One rule: nothing pastes without a committed `transcriptFinal` plus an
//! explicit user gesture (release, Enter, or Insert). Interim text is display
//! only. A turn that is superseded (release then summon before polish lands)
//! never inserts: every turn carries a generation, and only the latest may
//! paste — the same discipline as the desktop's voice turn loop.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::core::bridge::Bridge;
use crate::core::dictionary::Dictionary;
use crate::core::inserter::{plan_insert, refusal_message, InsertPlan};
use crate::core::polish::{apply_dictionary, dictionary_hint, polish_system};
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
}

impl DictationManager {
    pub fn new(data_root: PathBuf, store: PathBuf, sink: EventSink) -> Self {
        Self {
            data_root,
            store,
            sink,
            generation: Mutex::new(0),
            phase: Mutex::new(TurnPhase::Idle),
            raw: Mutex::new(String::new()),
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

    /// Hotkey pressed: ask the desktop to open the mic.
    pub fn start(&self) {
        let generation = self.next_generation();
        *self.phase.lock().unwrap() = TurnPhase::Listening;
        *self.raw.lock().unwrap() = String::new();
        (self.sink)(UiEvent::Dictation(DictationEvent::Listening));
        let data_root = self.data_root.clone();
        let sink = self.sink.clone();
        std::thread::spawn(move || {
            let result = Bridge::connect(&data_root).and_then(|bridge| {
                bridge.voice_command("startVoice").map(|_| ())?;
                check_serving_while_refused(&bridge);
                Ok(())
            });
            if let Err(error) = result {
                let _ = generation;
                sink(UiEvent::Dictation(DictationEvent::Failed {
                    message: error.message(),
                }));
                sink(UiEvent::Dictation(DictationEvent::Cancelled));
            }
        });
    }

    /// A committed line from the socket (already announced as `Polishing` by
    /// the session). Starts polish on a worker thread so the socket pump
    /// never blocks on the Brain.
    pub fn on_final(self: &Arc<Self>, text: String, app: String) {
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
            worker.polish_and_emit(generation, text, app);
        });
    }

    /// Hotkey released: stop the mic. The committed line arrives on the socket
    /// and `on_final` runs the rest.
    pub fn stop(&self) {
        let data_root = self.data_root.clone();
        std::thread::spawn(move || {
            let _ = Bridge::connect(&data_root)
                .and_then(|bridge| bridge.voice_command("stopVoice").map(|_| ()));
        });
    }

    pub fn cancel(&self) {
        self.next_generation();
        *self.phase.lock().unwrap() = TurnPhase::Idle;
        self.stop();
        (self.sink)(UiEvent::Dictation(DictationEvent::Cancelled));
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

struct Worker {
    manager: Arc<DictationManager>,
    data_root: PathBuf,
    store: PathBuf,
    sink: EventSink,
}

impl Worker {
    fn polish_and_emit(&self, generation: u64, raw: String, app: String) {
        let dict = Dictionary::load(&self.store);
        let pairs = dict.pairs();
        let deterministic = apply_dictionary(&raw, &pairs);

        let settings = load_app_style(&self.store, &app);
        let system = polish_system(&dictionary_hint(&pairs, 40), &app, &settings);

        let id = format!("wisper-{generation}");
        // The bool travels with the text: a deterministic fallback still
        // inserts, but the pill must say it was not the Brain that cleaned it.
        let (polished, fallback) = match Bridge::connect(&self.data_root) {
            Ok(bridge) => match bridge.polish(&system, &deterministic, &id) {
                Ok(reply) => {
                    check_serving_while_refused(&bridge);
                    (reply.trim().to_string(), false)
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
                    eprintln!("meliora-wisper: polish fell back to deterministic: {error}");
                    (deterministic.clone(), true)
                }
            },
            Err(error) => {
                // The desktop went away mid-turn. Losing the sentence is
                // worse than pasting it unpolished — and the pill says so.
                eprintln!("meliora-wisper: polish fell back to deterministic: {error}");
                (deterministic.clone(), true)
            }
        };

        // The user may have cancelled — or started a newer turn — while the
        // Brain worked. A superseded turn never inserts, not even its
        // fallback text.
        if !self.manager.is_current(generation) {
            return;
        }

        let snippets = Snippets::load(&self.store).pairs();
        match plan_insert(&raw, &polished, &snippets) {
            InsertPlan::Paste(text) => {
                self.manager.mark_done(generation);
                (self.sink)(UiEvent::Dictation(DictationEvent::Ready {
                    raw,
                    polished: text,
                    app,
                    fallback,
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
            &health.nonce,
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

/// Thin handle the view owns. The manager lives behind `Arc`; the view calls
/// these four verbs and renders what the sink sends back.
pub struct DictationHandle {
    pub manager: Arc<DictationManager>,
}

impl DictationHandle {
    pub fn start(&self) {
        self.manager.start();
    }

    pub fn cancel(&self) {
        self.manager.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn done_lands_only_on_the_current_turn() {
        let manager = test_manager();
        let first = manager.next_generation();
        *manager.phase.lock().unwrap() = TurnPhase::Polishing;
        let _second = manager.next_generation();
        manager.mark_done(first);
        assert_eq!(manager.phase(), TurnPhase::Polishing);
    }
}
