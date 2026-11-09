//! The desktop session: one event socket for the app's lifetime.
//!
//! Holds `WS /v1/voice/events` open, sends the `hello` frame once (what makes
//! Wisper appear in Desktop Settings → Extensions), and forwards frames to the
//! view through `EventSink`. Reconnects with bounded backoff when the gate
//! closes; a `402/403` is never retried in a loop — it goes back to
//! `/v1/health` and waits for `entitled: true` plus a fresh discovery file.
//!
//! The per-launch token never leaves this module.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::core::bridge::{find_discovery, Bridge, BridgeError, Discovery, Health, PROTOCOL};
use crate::core::{runtime, EventSink, LevelFrame, MicState, SessionState, UiEvent};

const EXTENSION_ID: &str = "meliora-wisper";
const EXTENSION_BUILD: &str = "meliora-wisper-0.1.0";

/// How often the desktop's microphone permission is re-read while the socket is
/// up. Cheap enough to keep running: the answer only changes when the user
/// grants or revokes it in System Settings.
const MIC_POLL: std::time::Duration = std::time::Duration::from_secs(10);

pub struct ExtensionSession {
    data_root: PathBuf,
    sink: EventSink,
}

impl ExtensionSession {
    pub fn new(data_root: PathBuf, sink: EventSink) -> Self {
        Self { data_root, sink }
    }

    pub fn start(self: Arc<Self>) {
        // Never `tokio::spawn` here: there is no Tokio runtime on GPUI's
        // main thread, and spawning against none aborts the process.
        runtime().spawn(async move { self.supervise().await });
    }

    async fn supervise(&self) {
        let mut backoff = std::time::Duration::from_secs(1);
        loop {
            match self.once().await {
                Ok(()) => {
                    backoff = std::time::Duration::from_secs(1);
                }
                Err(error) => {
                    // The gate state is a sentence, not a spinner: refusals
                    // name the code, absences name the wait.
                    match &error {
                        BridgeError::Http { code, message, .. } => {
                            (self.sink)(UiEvent::Session(SessionState::Refused {
                                code: code.clone(),
                                message: message.clone(),
                            }));
                        }
                        _ => {
                            (self.sink)(UiEvent::Session(SessionState::Waiting));
                        }
                    }
                    // A rate limit or a 5xx may clear on its own; a refused
                    // gate never changes by asking again in a loop.
                    backoff = if error.retryable() {
                        std::time::Duration::from_secs(2)
                    } else {
                        std::cmp::min(backoff * 2, std::time::Duration::from_secs(30))
                    };
                    eprintln!("meliora-wisper: session: {}", error.message());
                    tokio::time::sleep(backoff).await;
                }
            }
        }
    }

    async fn once(&self) -> Result<(), BridgeError> {
        // The whole prelude is blocking: `find_discovery` probes `/v1/health`
        // and each `reqwest::blocking` client owns a runtime of its own.
        // Dropping one on a Tokio worker panics the task ("Cannot drop a
        // runtime in a context where blocking is not allowed") and kills the
        // session for the rest of the run, so it all runs on the blocking
        // pool while the supervisor merely awaits.
        let root = self.data_root.clone();
        let (info, health) = tokio::task::spawn_blocking(move || {
            let info = find_discovery(&root)?;
            let health = health_blocking(&info)?;
            Ok::<_, BridgeError>((info, health))
        })
        .await
        .map_err(|_| BridgeError::NotRunning("Meliora Desktop is not answering yet.".into()))??;
        if !health.ok {
            return Err(BridgeError::Malformed(
                "Meliora Desktop's answer could not be read. Restart Meliora Desktop, then try again."
                    .into(),
            ));
        }
        // The contract's bar, checked on the live answer and not just the
        // file: this build speaks protocol 2 to the desktop named
        // `melioradesktop`. Anything else is a fake desktop or a stale
        // pointer, and the pill must say so rather than connect.
        if health.protocol != 0 && health.protocol != PROTOCOL {
            return Err(BridgeError::Protocol(
                "This build of MelioraWisper is out of date with Meliora Desktop. Update MelioraWisper, then try again."
                    .into(),
            ));
        }
        if !health.app.is_empty() && health.app != "melioradesktop" {
            return Err(BridgeError::Malformed(format!(
                "The lockfile at {} names '{}', not Meliora Desktop. Restart Meliora Desktop, then try again.",
                health.lockfile,
                health.app
            )));
        }
        if !health.is_entitled() {
            (self.sink)(UiEvent::Session(SessionState::HealthOnly {
                reason: health.reason.clone(),
                error: health.error.clone(),
            }));
            // The code belongs in the log; the sentence already went to the pill.
            eprintln!("meliora-wisper: {}", health.refusal_note());
            maybe_report_risk(&info, &health);
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            return Ok(());
        }
        (self.sink)(UiEvent::Session(SessionState::Ready {
            capabilities: health.capabilities.clone(),
        }));
        let watcher = self.watch_mic(info.clone());
        let result = self.run_socket(&info).await;
        watcher.abort();
        result
    }

    /// Watches the desktop's microphone permission for as long as the socket is
    /// up, and asks the desktop to request it once when it is not granted.
    ///
    /// Only Meliora Desktop can raise its own microphone prompt, so the check
    /// and the ask both go through the extension API: `/v1/voice/status`
    /// answers with the OS state, and `requestMicPermission` makes the desktop
    /// ask on its own behalf — the dialog names Meliora, never the pill.
    fn watch_mic(&self, info: Discovery) -> tokio::task::JoinHandle<()> {
        let sink = self.sink.clone();
        runtime().spawn(async move {
            let mut asked = false;
            let mut last = MicState::Unknown;
            loop {
                let discovery = info.clone();
                let ask = !asked;
                let state = tokio::task::spawn_blocking(move || Self::read_mic(&discovery, ask))
                    .await
                    .ok()
                    .flatten();
                asked = true;
                if let Some(state) = state {
                    if state != last {
                        last = state;
                        (sink)(UiEvent::Mic(state));
                    }
                }
                tokio::time::sleep(MIC_POLL).await;
            }
        })
    }

    /// One read of the desktop's microphone permission. `ask` makes the desktop
    /// raise its own prompt when the answer is not `granted` yet.
    fn read_mic(info: &Discovery, ask: bool) -> Option<MicState> {
        let bridge = Bridge::with_info(info.clone()).ok()?;
        let mut state = Self::mic_state(bridge.voice_status().ok()?);
        if ask && state != MicState::Granted {
            bridge.voice_command("requestMicPermission").ok();
            if let Ok(status) = bridge.voice_status() {
                state = Self::mic_state(status);
            }
        }
        Some(state)
    }

    /// The wire word from `status.micPermission`, in the pill's vocabulary.
    fn mic_state(status: Value) -> MicState {
        match status
            .pointer("/status/micPermission")
            .and_then(Value::as_str)
            .unwrap_or("")
        {
            "granted" => MicState::Granted,
            "undetermined" => MicState::Undetermined,
            "denied" => MicState::Denied,
            _ => MicState::Unknown,
        }
    }

    async fn run_socket(&self, info: &Discovery) -> Result<(), BridgeError> {
        let url = format!(
            "ws://127.0.0.1:{}/v1/voice/events?token={}",
            info.port, info.token
        );
        let (mut socket, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|error| {
                eprintln!("meliora-wisper: socket failed: {error}");
                BridgeError::NotRunning("Meliora Desktop is not answering yet.".into())
            })?;

        let hello = json!({
            "type": "hello",
            "payload": {
                "id": EXTENSION_ID,
                "name": "MelioraWisper",
                "developer": "Meliora",
                "description": "Dictate anywhere; polish with the Brain; paste where you type."
            }
        });
        let _ = socket.send(Message::Text(hello.to_string().into())).await;

        while let Some(frame) = socket.next().await {
            let text = match frame {
                Ok(Message::Text(text)) => text.to_string(),
                Ok(Message::Close(_)) => break,
                _ => continue,
            };
            self.on_frame(&text);
        }
        Ok(())
    }

    fn on_frame(&self, text: &str) {
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(_) => return,
        };
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = value.get("payload").cloned().unwrap_or(Value::Null);
        match kind {
            "voiceLevel" => {
                let bands = payload
                    .get("bands")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        let mut out = [0.0f32; 5];
                        for (i, slot) in out.iter_mut().enumerate() {
                            *slot = arr.get(i).and_then(Value::as_f64).unwrap_or(0.0) as f32;
                        }
                        out
                    })
                    .unwrap_or([0.0; 5]);
                (self.sink)(UiEvent::Levels(LevelFrame {
                    rms: payload.get("rms").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    bands,
                    is_speaking: payload
                        .get("isSpeaking")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                }));
            }
            "transcriptInterim" => {
                let text = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                (self.sink)(UiEvent::Interim(text));
            }
            "transcriptFinal" => {
                let text = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                (self.sink)(UiEvent::Dictation(crate::core::DictationEvent::Polishing {
                    raw: text,
                }));
            }
            _ => {}
        }
    }
}

fn health_blocking(info: &Discovery) -> Result<Health, BridgeError> {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .map_err(|_| BridgeError::NotRunning("Wisper could not reach Meliora Desktop.".into()))?;
    client
        .get(format!("http://127.0.0.1:{}/v1/health", info.port))
        .send()
        .map_err(|_| BridgeError::NotRunning("Meliora Desktop is not answering yet.".into()))?
        .json::<Health>()
        .map_err(|_| BridgeError::Malformed("Meliora Desktop's answer could not be read.".into()))
}

/// One best-effort advisory observation, on a worker thread so the caller
/// never blocks on it. Nonce-bound, evidence-only (status + capabilities —
/// never transcripts, paths or audio). The desktop may ignore it; that is a
/// feature.
pub fn report_observation(
    info: &Discovery,
    signal: &str,
    severity: &str,
    status: u16,
    capabilities: &[String],
    nonce: &str,
) {
    let body = risk_signal(
        EXTENSION_BUILD,
        signal,
        severity,
        nonce,
        status,
        capabilities,
    );
    let info = info.clone();
    std::thread::spawn(move || {
        if let Ok(bridge) = Bridge::with_info(info) {
            let _ = bridge.report_risk(&body);
        }
    });
}

/// One advisory signal per refusal reason, deduplicated so a health-only
/// gate does not become a report loop.
static LAST_RISK: Mutex<Option<String>> = Mutex::new(None);

fn maybe_report_risk(info: &Discovery, health: &Health) {
    let reason = health.reason.trim().to_string();
    let mut last = LAST_RISK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if last.as_deref() == Some(reason.as_str()) {
        return;
    }
    *last = Some(reason.clone());
    drop(last);
    report_observation(
        info,
        "health_only_while_listening",
        "warn",
        200,
        &health.capabilities,
        &health.nonce,
    );
}

/// Build the `POST /v1/risk` body. Pure so the redaction rule is testable: no
/// transcript, no path, no clipboard content, no token.
pub fn risk_signal(
    extension_build: &str,
    signal: &str,
    severity: &str,
    nonce: &str,
    status: u16,
    capabilities: &[String],
) -> Value {
    json!({
        "extension": "meliora-wisper",
        "build": extension_build,
        "signal": signal,
        "severity": severity,
        "subject": "melioradesktop",
        "observedAt": chrono::Utc::now().timestamp(),
        "nonce": nonce,
        "evidence": { "status": status, "capabilities": capabilities },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_signal_carries_no_transcript_and_no_token() {
        let signal = risk_signal(
            "meliora-wisper-0.1.0",
            "lease_missing_but_serving",
            "hard",
            "n",
            200,
            &["voice".to_string()],
        );
        let raw = signal.to_string();
        assert!(!raw.contains("token"));
        assert!(raw.contains("lease_missing_but_serving"));
    }
}
