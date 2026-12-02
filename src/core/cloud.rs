//! Cloud providers added in Wispr itself.
//!
//! Meliora Desktop reads a provider's key from its own Settings → Providers,
//! so an app that had none there showed OpenRouter as "unavailable" with no way
//! to fix it from here. Wispr now keeps its own keys (`cloud.json`, `0600`) and
//! can use a provider directly, for the words (an OpenAI-compatible
//! `/audio/transcriptions` endpoint) and for the clean-up (`/chat/completions`).
//! A key never leaves this file except in the `Authorization` header of the
//! request to that provider, and is never sent back to the page.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::core::restrict_file;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vendor {
    pub id: &'static str,
    pub label: &'static str,
    pub base: &'static str,
    pub stt_model: &'static str,
    pub chat_model: &'static str,
}

pub const VENDORS: [Vendor; 2] = [
    Vendor {
        id: "openrouter",
        label: "OpenRouter",
        base: "https://openrouter.ai/api/v1",
        stt_model: "openai/whisper-large-v3-turbo",
        chat_model: "openai/gpt-4o-mini",
    },
    Vendor {
        id: "groq",
        label: "Groq",
        base: "https://api.groq.com/openai/v1",
        stt_model: "whisper-large-v3-turbo",
        chat_model: "llama-3.3-70b-versatile",
    },
];

pub fn vendor(id: &str) -> Option<Vendor> {
    VENDORS.into_iter().find(|vendor| vendor.id == id)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub stt_model: String,
    #[serde(default)]
    pub chat_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Cloud {
    /// Where the words come from: a vendor id, or "" for Meliora Desktop.
    #[serde(default)]
    pub speech: String,
    /// What cleans them up: a vendor id, or "" for Meliora's own.
    #[serde(default)]
    pub polish: String,
    #[serde(default)]
    pub openrouter: Account,
    #[serde(default)]
    pub groq: Account,
}

fn path(store: &Path) -> std::path::PathBuf {
    store.join("cloud.json")
}

impl Cloud {
    pub fn load(store: &Path) -> Self {
        std::fs::read_to_string(path(store))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, store: &Path) -> Result<(), String> {
        let raw = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        let target = path(store);
        std::fs::create_dir_all(store).map_err(|error| error.to_string())?;
        std::fs::write(&target, raw).map_err(|error| error.to_string())?;
        restrict_file(&target);
        Ok(())
    }

    pub fn account(&self, id: &str) -> Option<&Account> {
        match id {
            "openrouter" => Some(&self.openrouter),
            "groq" => Some(&self.groq),
            _ => None,
        }
    }

    fn account_mut(&mut self, id: &str) -> Option<&mut Account> {
        match id {
            "openrouter" => Some(&mut self.openrouter),
            "groq" => Some(&mut self.groq),
            _ => None,
        }
    }

    /// Whether [id] can be used: it has a key.
    pub fn ready(&self, id: &str) -> bool {
        self.account(id).is_some_and(|account| !account.key.trim().is_empty())
    }

    /// Saves one provider's key and models. An empty key removes it, and a
    /// provider that is in use and loses its key goes back to Meliora.
    pub fn set_account(
        &mut self,
        id: &str,
        key: Option<&str>,
        stt_model: Option<&str>,
        chat_model: Option<&str>,
    ) -> Result<(), String> {
        let account = self
            .account_mut(id)
            .ok_or_else(|| format!("no provider \"{id}\""))?;
        if let Some(key) = key {
            account.key = key.trim().to_string();
        }
        if let Some(model) = stt_model {
            account.stt_model = model.trim().to_string();
        }
        if let Some(model) = chat_model {
            account.chat_model = model.trim().to_string();
        }
        if !self.ready(id) {
            if self.speech == id {
                self.speech.clear();
            }
            if self.polish == id {
                self.polish.clear();
            }
        }
        Ok(())
    }

    /// Chooses where the words or the clean-up come from.
    pub fn choose(&mut self, what: &str, id: &str) -> Result<(), String> {
        if !id.is_empty() && !self.ready(id) {
            return Err("Add that provider's API key first.".into());
        }
        match what {
            "speech" => self.speech = id.to_string(),
            "polish" => self.polish = id.to_string(),
            _ => return Err(format!("nothing called \"{what}\" to choose")),
        }
        Ok(())
    }
}

/// The provider the words come from, if one was chosen and has a key.
pub fn speech(store: &Path) -> Option<Route> {
    let cloud = Cloud::load(store);
    route(&cloud, &cloud.speech, true)
}

/// The provider that cleans the words up, if one was chosen and has a key.
pub fn polish(store: &Path) -> Option<Route> {
    let cloud = Cloud::load(store);
    route(&cloud, &cloud.polish, false)
}

fn route(cloud: &Cloud, id: &str, speech: bool) -> Option<Route> {
    let vendor = vendor(id)?;
    let account = cloud.account(id)?;
    if account.key.trim().is_empty() {
        return None;
    }
    let pick = |chosen: &str, default: &str| {
        if chosen.trim().is_empty() {
            default.to_string()
        } else {
            chosen.trim().to_string()
        }
    };
    Some(Route {
        label: vendor.label,
        base: vendor.base,
        key: account.key.trim().to_string(),
        model: if speech {
            pick(&account.stt_model, vendor.stt_model)
        } else {
            pick(&account.chat_model, vendor.chat_model)
        },
    })
}

pub struct Route {
    pub label: &'static str,
    pub base: &'static str,
    pub key: String,
    pub model: String,
}

fn client(seconds: u64) -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(seconds))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| format!("could not start the request: {error}"))
}

/// What a failed provider call says, without the key and without a page of JSON.
fn failure(label: &str, status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .or_else(|| value.get("error"))
                .and_then(|value| value.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default();
    match status {
        401 | 403 => format!("{label} did not accept the API key."),
        402 => format!("{label} says the account is out of credit."),
        429 => format!("{label} is rate limiting this key. Try again in a moment."),
        _ if !detail.is_empty() => format!("{label}: {detail}"),
        _ => format!("{label} answered {status}."),
    }
}

impl Route {
    /// One finished 16 kHz mono WAV, as text.
    pub fn transcribe(&self, wav: &[u8]) -> Result<String, String> {
        let boundary = format!("----wisper{:x}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| time.as_nanos())
            .unwrap_or(0));
        let body = multipart(&boundary, &self.model, wav);
        let response = client(60)?
            .post(format!("{}/audio/transcriptions", self.base))
            .bearer_auth(&self.key)
            .header(
                "Content-Type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .map_err(|error| format!("{} could not be reached: {}", self.label, error.without_url()))?;
        let status = response.status().as_u16();
        let text = response.text().unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(failure(self.label, status, &text));
        }
        serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.get("text").and_then(|t| t.as_str()).map(str::to_string))
            .ok_or_else(|| format!("{} answered without any text.", self.label))
    }

    /// One chat completion: a system prompt and the words.
    pub fn chat(&self, system: &str, text: &str) -> Result<String, String> {
        let body = serde_json::json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": text },
            ],
            "temperature": 0.2,
        });
        let response = client(60)?
            .post(format!("{}/chat/completions", self.base))
            .bearer_auth(&self.key)
            .json(&body)
            .send()
            .map_err(|error| format!("{} could not be reached: {}", self.label, error.without_url()))?;
        let status = response.status().as_u16();
        let text = response.text().unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(failure(self.label, status, &text));
        }
        let reply = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/choices/0/message/content")
                    .and_then(|content| content.as_str())
                    .map(|content| content.trim().to_string())
            })
            .unwrap_or_default();
        if reply.is_empty() {
            Err(format!("{} answered with no text.", self.label))
        } else {
            Ok(reply)
        }
    }
}

fn multipart(boundary: &str, model: &str, wav: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav.len() + 512);
    for (name, value) in [("model", model), ("response_format", "json")] {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_without_a_key_cannot_be_chosen() {
        let mut cloud = Cloud::default();
        assert!(cloud.choose("speech", "openrouter").is_err());
        cloud.set_account("openrouter", Some("sk-test"), None, None).unwrap();
        assert!(cloud.choose("speech", "openrouter").is_ok());
        assert_eq!(cloud.speech, "openrouter");
    }

    #[test]
    fn removing_a_key_returns_what_used_it_to_meliora() {
        let mut cloud = Cloud::default();
        cloud.set_account("groq", Some("gsk"), None, None).unwrap();
        cloud.choose("speech", "groq").unwrap();
        cloud.choose("polish", "groq").unwrap();
        cloud.set_account("groq", Some(""), None, None).unwrap();
        assert_eq!(cloud.speech, "");
        assert_eq!(cloud.polish, "");
    }

    #[test]
    fn models_default_to_the_vendors_and_can_be_overridden() {
        let mut cloud = Cloud::default();
        cloud.set_account("openrouter", Some("k"), None, None).unwrap();
        cloud.choose("speech", "openrouter").unwrap();
        let dir = tempfile::tempdir().unwrap();
        cloud.save(dir.path()).unwrap();
        assert_eq!(speech(dir.path()).unwrap().model, "openai/whisper-large-v3-turbo");
        cloud
            .set_account("openrouter", None, Some("openai/whisper-1"), None)
            .unwrap();
        cloud.save(dir.path()).unwrap();
        assert_eq!(speech(dir.path()).unwrap().model, "openai/whisper-1");
    }

    #[test]
    fn the_multipart_body_carries_the_model_the_audio_and_a_closing_boundary() {
        let body = multipart("B", "m", &[1, 2, 3]);
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("name=\"model\"\r\n\r\nm"));
        assert!(text.contains("filename=\"audio.wav\""));
        assert!(text.ends_with("\r\n--B--\r\n"));
    }

    #[test]
    fn a_refused_key_says_so_without_echoing_the_body() {
        let said = failure("Groq", 401, r#"{"error":{"message":"Invalid API Key sk-secret"}}"#);
        assert_eq!(said, "Groq did not accept the API key.");
    }
}
