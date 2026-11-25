# MelioraWisper — desktop bridge notes

Which desktop routes Wisper uses, which it deliberately does not, and what
each refusal means. The wire contract lives in the desktop repo
(`doc/meliora-extensions-contract.md`); the gate states in
`doc/extension-client-guide.md`. This file is the Wisper-shaped index into
both — not a second contract.

## Used

| Route | Purpose |
|---|---|
| `GET /v1/health` (no auth) | gate state before a token exists; `entitled`, `reason`, `error`, `risk_nonce` |
| discovery file `meliora-extensions.json` | per-launch `port` + `token`; `protocol: 2`, live `pid` required |
| `POST /v1/extensions/transcribe` | one finished 16 kHz mono WAV per turn; Wisper captures locally, the desktop transcribes |
| `POST /v1/extensions/transcribe/live` | display-only partials while the mic is open, when the selected catalog row is available |
| `GET /v1/extensions/models?kind=stt` | the desktop’s installed, batch-capable local engines; gates whether partials may run |
| `WS /v1/voice/events?token=` | `voiceLevel` (~60 Hz), `transcriptInterim`, `transcriptFinal`, `assistantPhase`; first frame is `hello` (`meliora-wisper`) |
| `POST /v1/inference/chat {target: brain, stream: false}` | one polish call per dictation with the cleanup system prompt |
| `POST /v1/risk` | one advisory observation when the desktop serves while refusing; evidence only (status + capabilities), bound to the health answer's `risk_nonce` |

## Not used, on purpose

- **No `/v1/perform`, no tool calls.** Wisper pastes text. It does not run
  the Brain's tool loop from a dictated sentence.
- **No `/v1/config` writes, no settings writes at all.** Per-app style lives
  in Wisper's own `styles.json`; the desktop's settings are read-only context.
- **No Brain address.** The `brain` target is a capability (`POST
  /v1/inference/chat`), never a URL. Wisper never dials the Brain directly.
- **One clip on `/v1/extensions/transcribe`, no samples on the socket.**
  Levels and text cross the WebSocket; the finished WAV takes the batch route.
  API keys have no path to either.
- **Cloud speech is not an option.** Wisper sends `model` only when its
  `settings.json` has an override; otherwise the desktop’s own selected engine
  answers. `/v1/extensions/models?kind=stt` excludes cloud engines, but the
  desktop’s default can still be cloud. That batch call returns
  `403 cloud_audio_not_enabled`; Wisper reports the policy refusal and does not
  substitute a local engine or retry it.
- **No `/v1/openai` fallback.** A `503` on the Brain means the pill says so.
  A client that asked for on-device inference must not be handed the network
  because it happened to be available.

## Gate sentences (extension-client-guide §4)

| `code` | Pill shows | Wisper does |
|---|---|---|
| `sign_in_required` (401) | Sign in to Meliora Desktop to dictate. | back to health, poll slowly |
| `entitlement_required` (402) | Dictation is a paid extension. Upgrade… | show upgrade path, no retry loop |
| `build_not_entitled` (403) | This Wisper build is not entitled. Reinstall… | no retry loop, report once |
| `cloud_audio_not_enabled` (403) | Wisper can only use on-device speech; choose a local model in Meliora Desktop settings | no retry, no automatic model substitution |
| `lease_trust_unconfigured` (403 dev) | developer-build problem, rebuild with the three defines | not shown to a user as their fault |
| `429 rate_limited` | Busy — try again in a moment | wait `Retry-After`, one retry |
| `503` on polish | Brain unavailable — pasted the raw words | insert deterministic text, say so |

A lease lost mid-dictation closes the socket (`entitlement_lost`): the turn
is discarded, the pill returns to health, the clipboard is untouched.
