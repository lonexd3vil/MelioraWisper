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

use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

use crate::core::bridge::{find_discovery, Bridge, BridgeError, Discovery, Health, PROTOCOL};
use crate::core::{runtime, EventSink, LevelFrame, SessionState, UiEvent};

pub(crate) const EXTENSION_ID: &str = "meliora-wisper";
const EXTENSION_BUILD: &str = "meliora-wisper-0.1.0";

/// The first frame on the event socket: who this app is.
///
/// `namespaces` is a claim about what to *show* in Settings → Extensions, not a
/// grant — the transport still refuses a namespace the reader turned off — and
/// it is what gives the gear its switches before the first request.
pub(crate) fn hello_frame() -> Value {
    json!({
        "type": "hello",
        "payload": {
            "id": EXTENSION_ID,
            "name": "MelioraWisper",
            "developer": "Meliora",
            "description": "Dictate anywhere; polish with the Brain; paste where you type.",
            "logo": logo(),
            "namespaces": ["voice", "transcription", "inference", "models"]
        }
    })
}

/// The app's own artwork, inlined: the desktop takes a logo only as a data
/// URI (never a path or a URL), under 24 KB.
fn logo() -> String {
    format!(
        "data:image/png;base64,{}",
        STANDARD.encode(include_bytes!("../../icons/64x64.png"))
    )
}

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
        // Hand over the history from before the desktop was told about
        // dictation. Once per install, off the socket's path.
        {
            let root = self.data_root.clone();
            tokio::task::spawn_blocking(move || {
                if let Some(n) = crate::core::context_backfill::run_once(&crate::core::store_dir(), &root) {
                    eprintln!("meliora-wisper: told the desktop about {n} earlier dictations");
                }
            });
        }
        self.run_socket(&info).await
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

        let hello = hello_frame();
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
            // The desktop's answer to our hello carries our configuration, and
            // it pushes the same object whenever it changes — from its own
            // window or from ours.
            "helloResult" | "settings" => {
                let settings = if kind == "helloResult" {
                    payload.get("settings").cloned().unwrap_or(Value::Null)
                } else {
                    payload
                };
                if settings.is_object() && crate::core::extconfig::apply(&settings) {
                    (self.sink)(UiEvent::Config);
                }
            }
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
                    // The desktop's own meter does not report a fundamental; a
                    // frame without one is unvoiced as far as the pill is
                    // concerned, and the row keeps its spectral colour.
                    pitch: payload.get("pitch").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                }));
            }
            "transcriptInterim" => {
                let text = payload
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                (self.sink)(UiEvent::Interim { text });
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
    risk_nonce: &str,
) {
    let body = risk_signal(
        EXTENSION_BUILD,
        signal,
        severity,
        risk_nonce,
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
        &health.risk_nonce,
    );
}

/// Build the `POST /v1/risk` body. Pure so the redaction rule is testable: no
/// transcript, no path, no clipboard content, no token.
pub fn risk_signal(
    extension_build: &str,
    signal: &str,
    severity: &str,
    risk_nonce: &str,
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
        "risk_nonce": risk_nonce,
        "evidence": { "status": status, "capabilities": capabilities },
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_hello_names_this_app_and_what_it_uses() {
        let frame = hello_frame();
        assert_eq!(frame["type"], "hello");
        assert_eq!(frame["payload"]["id"], EXTENSION_ID);
        // The gear draws these before the first request; they grant nothing.
        // What it calls: the live meter, speech to text, the polish pass and
        // the model lifecycle. The desktop shows a configuration for exactly
        // these, so declaring less hides a choice and declaring more offers one
        // this app never uses.
        assert_eq!(
            frame["payload"]["namespaces"],
            serde_json::json!(["voice", "transcription", "inference", "models"])
        );
    }

    use super::*;

    #[test]
    fn the_risk_body_names_the_field_the_route_takes() {
        // `POST /v1/risk` reads `risk_nonce`. A body keyed `nonce` is refused
        // as a replay, which is what the rename left behind in this client.
        let signal = risk_signal("b", "health_only_while_listening", "warn", "n", 200, &[]);
        assert_eq!(signal["risk_nonce"], "n");
        assert!(signal.get("nonce").is_none());
    }

    #[test]
    fn health_reads_the_per_launch_value_from_risk_nonce() {
        let health: Health = serde_json::from_str(
            r#"{"ok":true,"entitled":true,"reason":"","error":"","risk_nonce":"abc"}"#,
        )
        .expect("the answer parses");
        assert_eq!(health.risk_nonce, "abc");
        assert!(health.is_entitled());
    }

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
