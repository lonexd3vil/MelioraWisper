//! The client for the Meliora Extensions server.
//!
//! Implements the reader half of the desktop's
//! `doc/meliora-extensions-contract.md` and `doc/extension-client-guide.md`:
//! discovery file, pid liveness, protocol gate, health gate, voice commands
//! and one non-streaming inference call for polish.
//!
//! Rules kept here, inherited from meliora-search:
//!
//! * **Discovery is a file, not a guess.** `meliora-extensions.json` names the
//!   port and the per-launch token; the pid must be alive and `protocol` must
//!   be 2. A stale file is a leftover from a crash, not a desktop to talk to.
//! * **The token stays in Rust.** Nothing here returns it, logs it or puts it
//!   in an error string. `Debug` redacts it.
//! * **The desktop is authoritative.** Readiness, entitlement and the polished
//!   words come from the desktop. Nothing here fabricates a transcript.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::core::session::EXTENSION_ID;

/// The header that names this client on every request.
///
/// The desktop prices a request per client per namespace from it; a request
/// without it is anonymous, held to the floor and unraisable in Settings.
pub const EXTENSION_HEADER: &str = "X-Meliora-Extension";

/// The file the desktop writes while entitled.
pub const DISCOVERY_FILE: &str = "meliora-extensions.json";
/// The contract's default port. A discovery file's `port` always wins.
pub const DEFAULT_PORT: u16 = 8791;
/// The only wire version this build understands.
pub const PROTOCOL: u32 = 2;

const STATUS_TIMEOUT: Duration = Duration::from_secs(8);
const CHAT_TIMEOUT: Duration = Duration::from_secs(60);

/// The discovery document, exactly the fields the contract promises.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Discovery {
    pub app: String,
    pub protocol: u32,
    pub pid: u32,
    pub port: u16,
    pub token: String,
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub lockfile: String,
}

impl Discovery {
    pub fn lockfile(&self) -> &str {
        if self.lockfile.is_empty() {
            "meliora-extensions.json"
        } else {
            &self.lockfile
        }
    }
}

/// A `{:?}` of this struct in a log line would hand the bearer token to
/// whoever reads that output, so the derived `Debug` is replaced with one
/// that keeps the diagnostics and redacts the credential.
impl std::fmt::Debug for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discovery")
            .field("app", &self.app)
            .field("protocol", &self.protocol)
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("token", &"[redacted]")
            .field("started_at", &self.started_at)
            .field("capabilities", &self.capabilities)
            .field("lockfile", &self.lockfile)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeError {
    NotRunning(String),
    /// The desktop was reached but did not answer inside the time this request
    /// was given. A slow machine is not a closed desktop: the caller gives the
    /// next try longer instead of treating it as gone.
    TimedOut(String),
    Protocol(String),
    Http {
        status: u16,
        code: String,
        message: String,
        /// Seconds the desktop asked to wait (`Retry-After`, or the body's
        /// `retry_after`), when it said.
        retry_after: Option<u64>,
    },
    Malformed(String),
}

impl BridgeError {
    pub fn code(&self) -> &str {
        match self {
            Self::Http { code, .. } => code,
            _ => "",
        }
    }

    /// Only a rate limit or a 5xx is worth one retry. A refused gate
    /// (`401/402/403`) never changes by asking again in a loop.
    pub fn retryable(&self) -> bool {
        match self {
            Self::Http { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }

    /// The wait the desktop asked for, if it named one.
    pub fn retry_after(&self) -> Option<std::time::Duration> {
        match self {
            Self::Http {
                retry_after: Some(seconds),
                ..
            } => Some(std::time::Duration::from_secs(*seconds)),
            _ => None,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::NotRunning(reason)
            | Self::TimedOut(reason)
            | Self::Protocol(reason)
            | Self::Malformed(reason) => reason.clone(),
            Self::Http {
                status, message, ..
            } => {
                if message.is_empty() {
                    format!("Meliora Desktop answered HTTP {status}.")
                } else {
                    message.clone()
                }
            }
        }
    }
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for BridgeError {}

/// Percent-encodes one query value.
///
/// Engine ids are simple today (`parakeet-ultra`), and the encoding is still
/// here because a model id is data from the desktop, not a constant this
/// binary owns: an id with `&` or a space must not become a different request.
/// One transcript line from a streaming session: a partial replaces the
/// previous partial of the same `index`; the final closes it.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamSegment {
    pub index: u64,
    pub text: String,
    pub is_final: bool,
    pub speaker: Option<String>,
}

impl StreamSegment {
    /// Read `{"segments": [...]}`, skipping entries that are not segments.
    pub fn list(value: &Value) -> Vec<StreamSegment> {
        value
            .get("segments")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        Some(StreamSegment {
                            index: item.get("index")?.as_u64()?,
                            text: item.get("text")?.as_str()?.to_string(),
                            is_final: item.get("final").and_then(Value::as_bool).unwrap_or(false),
                            speaker: item
                                .get("speaker")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Folds streamed segments into the running text: finals are kept in line
/// order, and the open partial of the latest line is appended.
#[derive(Debug, Default)]
pub struct StreamText {
    lines: std::collections::BTreeMap<u64, (String, bool)>,
}

impl StreamText {
    pub fn apply(&mut self, segments: &[StreamSegment]) {
        for segment in segments {
            let closed = self
                .lines
                .get(&segment.index)
                .is_some_and(|(_, done)| *done);
            if closed && !segment.is_final {
                continue; // a late partial never reopens a committed line
            }
            self.lines
                .insert(segment.index, (segment.text.clone(), segment.is_final));
        }
    }

    pub fn text(&self) -> String {
        self.lines
            .values()
            .map(|(text, _)| text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The two gate states a client cannot work around, in the desktop's own words.
///
/// A signed-out desktop and a free account both mean "no extensions", and both
/// are answers rather than faults: the sentence names the state and the action,
/// and it is identical in every extension so one gate never reads as four
/// different breakages. `reason` is the desktop's code; anything else keeps the
/// caller's own wording.
pub fn gate_refusal(code: &str) -> Option<&'static str> {
    match code.trim() {
        "sign_in_required" => Some(
            "Meliora Desktop is open but signed out, so extensions will not run. Sign in to a Meliora account in Meliora Desktop, then try again.",
        ),
        "entitlement_required" => Some(
            "Meliora Desktop is open with an account whose plan does not include extensions, so extensions will not run. Upgrade in Meliora Desktop, then try again.",
        ),
        _ => None,
    }
}

fn refusal_code(status: u16, server_code: &str) -> String {
    let server_code = server_code.trim();
    if matches!(
        server_code,
        "sign_in_required"
            | "lease_trust_unconfigured"
            | "entitlement_required"
            | "build_not_entitled"
            | "lease_invalid"
            | "lease_revoked"
            | "machine_not_bound"
            | "entitlement_unverified"
            | "lease_unconfigured"
            | "cloud_audio_not_enabled"
    ) {
        return server_code.to_string();
    }
    match status {
        401 => "sign_in_required".to_string(),
        402 => "entitlement_required".to_string(),
        403 => "build_not_entitled".to_string(),
        _ => server_code.to_string(),
    }
}

/// Parse and validate a discovery document without touching the network or the
/// process table. Pure so the protocol gate is testable with literal JSON.
pub fn parse_discovery(raw: &str) -> Result<Discovery, BridgeError> {
    let info: Discovery = serde_json::from_str(raw).map_err(|error| {
        eprintln!("meliora-wisper: unreadable discovery document: {error}");
        BridgeError::Malformed(
            "Meliora Desktop's connection details could not be read. Restart Meliora Desktop, then try again."
                .into(),
        )
    })?;
    if info.protocol != PROTOCOL {
        return Err(BridgeError::Protocol(
            "This build of MelioraWisper is out of date with Meliora Desktop. Update MelioraWisper, then try again."
                .into(),
        ));
    }
    if info.port == 0 || info.token.trim().is_empty() || info.app.trim().is_empty() {
        return Err(BridgeError::Malformed(
            "Meliora Desktop's connection details are incomplete. Restart Meliora Desktop, then try again."
                .into(),
        ));
    }
    Ok(info)
}

/// Whether a pid still exists. Signal 0 checks without delivering anything.
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
            .unwrap_or(true)
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

fn read_discovery(path: &Path) -> Result<Discovery, BridgeError> {
    let raw = std::fs::read_to_string(path).map_err(|error| {
        eprintln!("meliora-wisper: could not read {}: {error}", path.display());
        BridgeError::NotRunning(
            "Meliora Desktop is not sharing its connection details right now. Restart Meliora Desktop, then try again."
                .into(),
        )
    })?;
    parse_discovery(&raw)
}

/// One unauthenticated `GET /v1/health`: the gate state before a token exists.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub protocol: u32,
    #[serde(default)]
    pub lockfile: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub entitled: Option<bool>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub error: String,
    /// The listener's per-launch value, published as `risk_nonce`: the field
    /// `POST /v1/risk` takes. It is not the lease's signed `nonce` claim, which
    /// names the health key — two fields, two jobs, and the answer spells them
    /// differently since the rename.
    #[serde(default, rename = "risk_nonce")]
    pub risk_nonce: String,
}

impl Health {
    pub fn is_entitled(&self) -> bool {
        self.entitled.unwrap_or(true)
    }

    pub fn refusal_detail(&self) -> String {
        // Signed out and plan-less are refusals, not faults: the desktop's
        // shared sentence is shown as written, because "dictation is closed:
        // this plan does not include extensions" describes a broken feature
        // instead of an account decision.
        if let Some(sentence) = gate_refusal(&self.reason) {
            return sentence.to_string();
        }
        let error = self.error.trim();
        if !error.is_empty() {
            return format!("Meliora Desktop is open but dictation is closed: {error}");
        }
        let reason = self.reason.trim();
        if !reason.is_empty() {
            return format!("Meliora Desktop is open but dictation is closed ({reason}).");
        }
        "Meliora Desktop is open but has not published dictation. Wait a moment and try again."
            .to_string()
    }

    pub fn refusal_note(&self) -> String {
        let reason = self.reason.trim();
        if reason.is_empty() {
            "health-only without a reason".to_string()
        } else {
            format!("health-only: {reason}")
        }
    }
}

fn health_at(port: u16, timeout: Duration) -> Result<Health, BridgeError> {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|error| {
            eprintln!("meliora-wisper: could not build the health client: {error}");
            BridgeError::Malformed("Wisper could not prepare its connection.".into())
        })?;
    client
        .get(format!("http://127.0.0.1:{port}/v1/health"))
        .header("Accept", "application/json")
        .send()
        .map_err(|_| {
            BridgeError::NotRunning(
                "Meliora Desktop is not answering yet. Open Meliora Desktop, then try again."
                    .into(),
            )
        })?
        .json::<Health>()
        .map_err(|error| {
            eprintln!("meliora-wisper: unreadable health answer: {error}");
            BridgeError::Malformed(
                "Meliora Desktop's answer could not be read. Restart Meliora Desktop, then try again."
                    .into(),
            )
        })
}

fn discovery_paths(data_root: &Path, name: &str, depth: u8) -> Vec<PathBuf> {
    let mut paths = vec![data_root.join(name)];
    if depth == 0 {
        return paths;
    }
    if let Ok(entries) = std::fs::read_dir(data_root) {
        for entry in entries.flatten() {
            let dir = entry.path();
            if dir.is_dir() {
                paths.extend(discovery_paths(&dir, name, depth - 1));
            }
        }
    }
    paths
}

static DISCOVERY_NOTE: Mutex<Option<String>> = Mutex::new(None);

fn note_discovery_failure(reason: String) {
    let mut last = DISCOVERY_NOTE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if last.as_deref() == Some(reason.as_str()) {
        return;
    }
    eprintln!("meliora-wisper: {reason}");
    *last = Some(reason);
}

fn clear_discovery_failure() {
    *DISCOVERY_NOTE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = None;
}

/// Find the live desktop discovery file under the application-support root.
pub fn find_discovery(data_root: &Path) -> Result<Discovery, BridgeError> {
    if let Ok(explicit) = std::env::var("MELIORA_EXTENSIONS_LOCKFILE") {
        if !explicit.trim().is_empty() {
            let info = read_discovery(Path::new(&explicit))?;
            if pid_alive(info.pid) {
                clear_discovery_failure();
                return Ok(info);
            }
            return Err(BridgeError::NotRunning(
                "Meliora Desktop is not open. Open Meliora Desktop, then try again.".into(),
            ));
        }
    }

    let mut candidates: Vec<Discovery> = Vec::new();
    let mut rejected: Vec<String> = Vec::new();
    let mut probe_ports: Vec<u16> = Vec::new();

    let mut consider = |path: PathBuf| match read_discovery(&path) {
        Ok(info) => {
            if pid_alive(info.pid) {
                candidates.push(info);
            } else {
                rejected.push("an earlier session has ended".into());
                if info.port != 0 && !probe_ports.contains(&info.port) {
                    probe_ports.push(info.port);
                }
            }
        }
        Err(error) => rejected.push(error.message()),
    };

    for path in discovery_paths(data_root, DISCOVERY_FILE, 2) {
        if path.is_file() {
            consider(path);
        }
    }

    candidates.sort_by_key(|info| std::cmp::Reverse(info.started_at.clone()));
    if let Some(info) = candidates.into_iter().next() {
        clear_discovery_failure();
        return Ok(info);
    }

    let mut detail =
        String::from("Meliora Desktop is not open. Open Meliora Desktop, then try again.");
    if !probe_ports.contains(&DEFAULT_PORT) {
        probe_ports.push(DEFAULT_PORT);
    }
    for port in probe_ports {
        if let Ok(health) = health_at(port, Duration::from_secs(1)) {
            if !health.is_entitled() {
                detail = health.refusal_detail();
            } else {
                // A desktop that answers but whose file this app never found is
                // not "starting up": naming the missing file is the only
                // sentence the caller can act on.
                detail.push_str(&format!(
                    " Meliora Desktop is answering on port {port}, but {DISCOVERY_FILE} was not found under {}. Restart Meliora Desktop, then try again.",
                    data_root.display()
                ));
            }
            break;
        }
    }
    rejected.sort();
    rejected.dedup();
    if !rejected.is_empty() {
        note_discovery_failure(format!("no usable discovery: {}", rejected.join("; ")));
    }
    Err(BridgeError::NotRunning(detail))
}

/// A connected extensions server. One client per operation; loopback only.
pub struct Bridge {
    pub info: Discovery,
    client: reqwest::blocking::Client,
}

impl Bridge {
    pub fn connect(data_root: &Path) -> Result<Self, BridgeError> {
        let info = find_discovery(data_root)?;
        Self::with_info(info)
    }

    pub fn with_info(info: Discovery) -> Result<Self, BridgeError> {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                eprintln!("meliora-wisper: could not build the request client: {error}");
                BridgeError::Malformed("Wisper could not prepare its connection.".into())
            })?;
        Ok(Self { info, client })
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.info.port)
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, BridgeError> {
        let mut request = self
            .client
            .request(method, self.url(path))
            .timeout(timeout)
            .bearer_auth(&self.info.token)
            .header("Accept", "application/json")
            // Who is asking. The desktop prices a request per client per
            // namespace from this header; without it the signal is anonymous
            // and held to six a minute, which a burst of refusals would spend.
            .header(EXTENSION_HEADER, EXTENSION_ID);
        if let Some(value) = body {
            request = request.json(value);
        }
        let response = request.send().map_err(|error| {
            if error.is_connect() {
                BridgeError::NotRunning(
                    "Meliora Desktop is not open. Open Meliora Desktop, then try again.".into(),
                )
            } else if error.is_timeout() {
                // A cold engine downloads its weights on first use, and that
                // download outlasts any request timeout. Saying so is the only
                // sentence the person can act on.
                eprintln!("meliora-wisper: request timed out: {error}");
                BridgeError::TimedOut(
                    "Meliora Desktop did not answer in time. A speech model may still be downloading in Meliora → Models — wait for it to finish, then try again."
                        .into(),
                )
            } else {
                eprintln!("meliora-wisper: request failed: {error}");
                BridgeError::NotRunning("Wisper could not reach Meliora Desktop. Try again.".into())
            }
        })?;

        let status = response.status();
        let header_retry = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok());
        let text = response.text().map_err(|error| {
            eprintln!("meliora-wisper: could not read an answer: {error}");
            BridgeError::Malformed("Wisper could not read Meliora Desktop's answer.".into())
        })?;
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            eprintln!("meliora-wisper: unreadable answer (HTTP {status}): {error}");
            BridgeError::Malformed("Meliora Desktop sent an answer Wisper could not read.".into())
        })?;

        if !status.is_success() {
            let code = refusal_code(
                status.as_u16(),
                value
                    .pointer("/error/code")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("code").and_then(Value::as_str))
                    .unwrap_or(""),
            );
            let mut message = value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| value.get("error").and_then(Value::as_str))
                .or_else(|| value.get("reason").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            if message.is_empty() {
                message = "Meliora Desktop could not answer that request. Try again.".to_string();
            }
            // The code wins over the status: a 401 that says
            // `sign_in_required` is the account, not a token this build has to
            // re-negotiate, and telling the person to reopen the app would
            // leave them reopening it. Only the remaining 401s are the stale
            // token the sentence was written for.
            if let Some(sentence) = gate_refusal(&code) {
                message = sentence.to_string();
            } else if status.as_u16() == 401 {
                eprintln!(
                    "meliora-wisper: the token in {} was rejected",
                    self.info.lockfile()
                );
                message = "Meliora Desktop no longer recognises Wisper. Reopen Meliora Desktop so the two can reconnect."
                    .to_string();
            }
            let retry_after = header_retry.or_else(|| {
                value
                    .pointer("/error/retry_after")
                    .or_else(|| value.get("retry_after"))
                    .and_then(Value::as_u64)
            });
            return Err(BridgeError::Http {
                status: status.as_u16(),
                code,
                message,
                retry_after,
            });
        }
        Ok(value)
    }

    /// The live gate, on demand: what `/v1/health` says right now. Used to
    /// notice a desktop that serves our calls while refusing entitlement.
    pub fn health(&self) -> Result<Health, BridgeError> {
        health_at(self.info.port, STATUS_TIMEOUT)
    }

    /// `GET /v1/extension/options`: the choices that apply to this app — chat
    /// providers (and one provider's models when [`provider`] is given),
    /// speech engines. Only the kinds this app uses are in the answer.
    pub fn config_options(&self, provider: &str, refresh: bool) -> Result<Value, BridgeError> {
        let mut path = String::from("/v1/extension/options");
        let mut query = Vec::new();
        if !provider.trim().is_empty() {
            query.push(format!("provider={}", encode_query(provider.trim())));
        }
        if refresh {
            query.push("refresh=1".to_string());
        }
        if !query.is_empty() {
            path.push('?');
            path.push_str(&query.join("&"));
        }
        // An agent has to be started to list its models; allow for that.
        self.request(reqwest::Method::GET, &path, None, Duration::from_secs(60))
    }

    /// `PUT /v1/extension/settings`: change one of this app's own
    /// preferences. The answer carries the settings now in force.
    pub fn put_config(&self, patch: &Value) -> Result<Value, BridgeError> {
        self.request(
            reqwest::Method::PUT,
            "/v1/extension/settings",
            Some(patch),
            STATUS_TIMEOUT,
        )
    }

    /// `POST /v1/extensions/transcribe` with a finished 16 kHz mono WAV.
    pub fn transcribe(&self, wav: &[u8], model: Option<&str>) -> Result<String, BridgeError> {
        self.transcribe_within(wav, model, CHAT_TIMEOUT)
    }

    /// The same, allowed [timeout] to answer: a slow Mac decoding a long
    /// segment needs longer than a fast one, and the caller knows how long.
    pub fn transcribe_within(
        &self,
        wav: &[u8],
        model: Option<&str>,
        timeout: Duration,
    ) -> Result<String, BridgeError> {
        let mut body = json!({ "audio_base64": STANDARD.encode(wav) });
        if let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) {
            body["model"] = Value::String(model.to_string());
        }
        let value = self.request(
            reqwest::Method::POST,
            "/v1/extensions/transcribe",
            Some(&body),
            timeout,
        )?;
        value
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| BridgeError::Malformed("the transcription response has no text".into()))
    }

    /// Start loading a speech engine now: `POST /v1/extensions/models/load`.
    ///
    /// The answer is the state at that instant — `preparing` while the weights
    /// download or compile, `ready` once the manager is resident, `failed` with
    /// the engine's sentence. The desktop answers before the load finishes on
    /// purpose; [`Bridge::model_state`] is how a caller watches the rest without
    /// holding one request open for a multi-gigabyte download.
    pub fn load_model(&self, model: &str) -> Result<crate::core::models::ModelState, BridgeError> {
        let body = json!({ "model": model });
        let value = self.request(
            reqwest::Method::POST,
            "/v1/extensions/models/load",
            Some(&body),
            STATUS_TIMEOUT,
        )?;
        Ok(crate::core::models::ModelState::from_value(&value))
    }

    /// The current lifecycle without changing it:
    /// `GET /v1/extensions/models/state?model=…`.
    ///
    /// A read, not a load: polling this while `preparing` lets the row show
    /// the desktop's real fraction and sentence, and it never restarts work
    /// that is already running.
    pub fn model_state(&self, model: &str) -> Result<crate::core::models::ModelState, BridgeError> {
        let path = format!("/v1/extensions/models/state?model={}", encode_query(model));
        let value = self.request(reqwest::Method::GET, &path, None, STATUS_TIMEOUT)?;
        Ok(crate::core::models::ModelState::from_value(&value))
    }

    /// Release a speech engine from the desktop's memory:
    /// `POST /v1/extensions/models/unload`.
    ///
    /// Files stay on disk. Chosen when "Meliora default" is picked, so the
    /// override does not leave a model resident that nothing will name again.
    pub fn unload_model(
        &self,
        model: &str,
    ) -> Result<crate::core::models::ModelState, BridgeError> {
        let body = json!({ "model": model });
        let value = self.request(
            reqwest::Method::POST,
            "/v1/extensions/models/unload",
            Some(&body),
            STATUS_TIMEOUT,
        )?;
        Ok(crate::core::models::ModelState::from_value(&value))
    }

    /// A partial for the words so far: `POST /v1/extensions/transcribe/live`.
    ///
    /// The body is the whole clip captured to this point; the desktop decodes
    /// its tail. Display only — the committed line always comes from
    /// [`Bridge::transcribe`] with the finished WAV.
    pub fn live_transcribe(&self, wav: &[u8], model: Option<&str>) -> Result<String, BridgeError> {
        let mut body = json!({ "audio_base64": STANDARD.encode(wav), "window_seconds": 12 });
        if let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) {
            body["model"] = Value::String(model.to_string());
        }
        let value = self.request(
            reqwest::Method::POST,
            "/v1/extensions/transcribe/live",
            Some(&body),
            Duration::from_secs(20),
        )?;
        value
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| BridgeError::Malformed("the live answer has no text".into()))
    }

    /// Open a streaming transcription session:
    /// `POST /v1/extensions/transcribe/stream`. The answer is the session id.
    ///
    /// A desktop that predates the route answers 404 or 501, which the caller
    /// takes as "use the polling pass instead" ([`Bridge::live_transcribe`]).
    pub fn stream_start(&self, model: Option<&str>) -> Result<String, BridgeError> {
        let mut body = json!({});
        if let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) {
            body["model"] = Value::String(model.to_string());
        }
        let value = self.request(
            reqwest::Method::POST,
            "/v1/extensions/transcribe/stream",
            Some(&body),
            STATUS_TIMEOUT,
        )?;
        value
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| BridgeError::Malformed("the stream answer has no session".into()))
    }

    /// Send new audio (raw 16 kHz mono PCM16) and read back the segments the
    /// desktop has produced since the last call.
    pub fn stream_audio(
        &self,
        session: &str,
        pcm: &[u8],
    ) -> Result<Vec<StreamSegment>, BridgeError> {
        let body = json!({ "audio_base64": STANDARD.encode(pcm) });
        let value = self.request(
            reqwest::Method::POST,
            &format!("/v1/extensions/transcribe/stream/{session}/audio"),
            Some(&body),
            Duration::from_secs(20),
        )?;
        Ok(StreamSegment::list(&value))
    }

    /// Finish the session and read the remaining segments.
    pub fn stream_finish(&self, session: &str) -> Result<Vec<StreamSegment>, BridgeError> {
        let value = self.request(
            reqwest::Method::POST,
            &format!("/v1/extensions/transcribe/stream/{session}/finish"),
            Some(&json!({})),
            Duration::from_secs(20),
        )?;
        Ok(StreamSegment::list(&value))
    }

    /// The installed batch STT models from `GET /v1/extensions/models?kind=stt`.
    pub fn stt_models(&self) -> Result<Vec<crate::core::models::SttModel>, BridgeError> {
        let value = self.request(
            reqwest::Method::GET,
            "/v1/extensions/models?kind=stt",
            None,
            STATUS_TIMEOUT,
        )?;
        let rows = value
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let id = row.get("id").and_then(Value::as_str)?.trim().to_string();
                if id.is_empty() {
                    return None;
                }
                let label = row
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_string();
                let available = row
                    .get("available")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let state = row
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("idle")
                    .to_string();
                let progress = row.get("progress").and_then(Value::as_f64).unwrap_or(-1.0);
                let detail = row
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                Some(crate::core::models::SttModel {
                    id,
                    label,
                    available,
                    state,
                    progress,
                    detail,
                    streaming: row.get("streaming").and_then(Value::as_bool),
                    selected: row
                        .get("selected")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                })
            })
            .collect())
    }

    /// `POST /v1/context/events` (contract §8c): tell the desktop what was
    /// dictated so its memory can learn from it. Best-effort — the caller
    /// ignores the result, and a desktop that has activity sharing switched off
    /// simply refuses.
    pub fn post_context(&self, text: &str, at: &str) -> Result<Value, BridgeError> {
        let body = json!({ "events": [{ "kind": "dictation", "text": text, "at": at }] });
        self.request(
            reqwest::Method::POST,
            "/v1/context/events",
            Some(&body),
            CHAT_TIMEOUT,
        )
    }

    /// The same endpoint with a body the caller built (a batch).
    pub fn post_context_events(&self, body: &Value) -> Result<Value, BridgeError> {
        self.request(
            reqwest::Method::POST,
            "/v1/context/events",
            Some(body),
            CHAT_TIMEOUT,
        )
    }

    /// One non-streaming polish call: `target: brain`, no streaming, one id.
    /// The caller builds the system prompt in `core::polish`; this only sends it.
    pub fn polish(&self, system: &str, text: &str, id: &str) -> Result<String, BridgeError> {
        let body = json!({
            "target": "brain",
            "messages": [{ "role": "user", "content": text }],
            "system": system,
            "stream": false,
            "id": id,
        });
        let value = self.request(
            reqwest::Method::POST,
            "/v1/inference/chat",
            Some(&body),
            CHAT_TIMEOUT,
        )?;
        if value.get("ok").and_then(Value::as_bool) == Some(false) {
            let reason = value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Meliora Desktop refused the polish request");
            return Err(BridgeError::Malformed(reason.to_string()));
        }
        let reply = value
            .get("reply")
            .and_then(Value::as_str)
            .or_else(|| value.get("text").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        if reply.trim().is_empty() {
            return Err(BridgeError::Malformed(
                "Meliora Desktop answered with no text. Try again.".to_string(),
            ));
        }
        Ok(reply)
    }

    /// `POST /v1/risk` — one typed observation. Advisory: the desktop decides.
    pub fn report_risk(&self, signal: &Value) -> Result<(), BridgeError> {
        let _ = self.request(
            reqwest::Method::POST,
            "/v1/risk",
            Some(signal),
            STATUS_TIMEOUT,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{StreamSegment, StreamText};
    use serde_json::json;

    #[test]
    fn stream_segments_are_read_and_junk_is_skipped() {
        let value = json!({"segments": [
            {"index": 0, "text": "hello", "final": false},
            {"index": 0, "text": "hello there", "final": true, "speaker": "Speaker 1"},
            {"text": "no index"},
            "not an object"
        ]});
        let list = StreamSegment::list(&value);
        assert_eq!(list.len(), 2);
        assert!(list[1].is_final);
        assert_eq!(list[1].speaker.as_deref(), Some("Speaker 1"));
        assert!(StreamSegment::list(&json!({})).is_empty());
    }

    #[test]
    fn running_text_keeps_finals_and_replaces_the_open_partial() {
        let seg = |index, text: &str, is_final| StreamSegment {
            index,
            text: text.into(),
            is_final,
            speaker: None,
        };
        let mut text = StreamText::default();
        text.apply(&[seg(0, "hello", false)]);
        text.apply(&[seg(0, "hello there", false)]);
        assert_eq!(text.text(), "hello there");
        text.apply(&[seg(0, "hello there.", true), seg(1, "how", false)]);
        assert_eq!(text.text(), "hello there. how");
        // A partial that arrives late never reopens a committed line.
        text.apply(&[seg(0, "stale", false)]);
        assert_eq!(text.text(), "hello there. how");
    }

    use super::*;

    fn discovery_json(protocol: u32, port: u16, token: &str) -> String {
        format!(
            r#"{{"app":"melioradesktop","protocol":{protocol},"pid":{},"port":{port},"token":"{token}","startedAt":"2026-11-01T09:41:07.123Z","capabilities":["voice","inference"],"lockfile":"/tmp/meliora-extensions.json"}}"#,
            std::process::id()
        )
    }

    #[test]
    fn the_contract_protocol_is_accepted() {
        let info = parse_discovery(&discovery_json(2, 8791, "a63f")).unwrap();
        assert_eq!(info.port, 8791);
        assert!(info.capabilities.contains(&"voice".to_string()));
    }

    #[test]
    fn an_unknown_protocol_is_refused() {
        let error = parse_discovery(&discovery_json(1, 8791, "a63f")).unwrap_err();
        assert!(matches!(error, BridgeError::Protocol(_)));
    }

    #[test]
    fn debug_never_prints_the_bridge_token() {
        let info = parse_discovery(&discovery_json(2, 8791, "mgl-bridge-secret")).unwrap();
        let rendered = format!("{info:?}");
        assert!(!rendered.contains("mgl-bridge-secret"));
        assert!(rendered.contains("[redacted]"));
    }

    #[test]
    fn a_missing_port_or_token_is_malformed() {
        assert!(matches!(
            parse_discovery(&discovery_json(2, 0, "a63f")),
            Err(BridgeError::Malformed(_))
        ));
        assert!(matches!(
            parse_discovery(&discovery_json(2, 8791, "  ")),
            Err(BridgeError::Malformed(_))
        ));
    }

    #[test]
    fn gate_codes_survive_refusal_mapping() {
        assert_eq!(
            refusal_code(402, "entitlement_required"),
            "entitlement_required"
        );
        assert_eq!(refusal_code(401, ""), "sign_in_required");
        assert_eq!(refusal_code(403, ""), "build_not_entitled");
        assert_eq!(
            refusal_code(403, "cloud_audio_not_enabled"),
            "cloud_audio_not_enabled"
        );
    }

    #[test]
    fn the_two_account_states_are_refusals_not_broken_dictation() {
        // Signed out and a plan without extensions are the same gate for a
        // client: both refuse, and both are named in the desktop's own words
        // so search, dictation and the pet say one thing about one state.
        assert_eq!(gate_refusal(" sign_in_required "), Some("Meliora Desktop is open but signed out, so extensions will not run. Sign in to a Meliora account in Meliora Desktop, then try again."));
        assert_eq!(gate_refusal("entitlement_required"), Some("Meliora Desktop is open with an account whose plan does not include extensions, so extensions will not run. Upgrade in Meliora Desktop, then try again."));
        assert_eq!(gate_refusal("build_not_entitled"), None);

        let health: Health = serde_json::from_str(
            r#"{"ok":true,"app":"melioradesktop","protocol":2,"lockfile":"",
                "capabilities":[],"entitled":false,
                "reason":"entitlement_required",
                "error":"This account’s plan does not include extensions."}"#,
        )
        .unwrap();
        // The wrapper ("dictation is closed: …") turned a plan into an
        // apparent breakage; the shared sentence replaces the desktop's older
        // body text as well.
        assert_eq!(
            health.refusal_detail(),
            gate_refusal("entitlement_required").unwrap()
        );
    }

    #[test]
    fn only_rate_limits_and_server_errors_are_retryable() {
        let retry = BridgeError::Http {
            status: 429,
            code: "x".into(),
            message: "x".into(),
            retry_after: Some(7),
        };
        let no_retry = BridgeError::Http {
            status: 402,
            code: "entitlement_required".into(),
            message: "x".into(),
            retry_after: None,
        };
        assert!(retry.retryable());
        assert!(!no_retry.retryable());
        assert_eq!(retry.retry_after(), Some(Duration::from_secs(7)));
        assert_eq!(no_retry.retry_after(), None);
    }
}
