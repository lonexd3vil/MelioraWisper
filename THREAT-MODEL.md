# Threat model — MelioraWisper

Status: **scaffold, pre-paid-gate**. Wisper is a dictate-anywhere extension:
it records on this Mac, borrows the desktop's transcription and Brain, polishes
the words, and pastes them into whatever app has focus. What it is *not* yet is
a paid surface, because the desktop's extension server is gated by an account
lease and Wisper honours that gate rather than enforcing it.

This document is the Wisper half of the family record. The other parts are
[`meliora-search/THREAT-MODEL.md`](../meliora-search/THREAT-MODEL.md),
the companion's
[`MelioraAssistant/THREAT-MODEL.md`](../MelioraAssistant/THREAT-MODEL.md),
[`AppleIntelligenceManagement/THREAT-MODEL.md`](../AppleIntelligenceManagement/THREAT-MODEL.md),
and the desktop's own
[`THREAT-MODEL.md`](../desktop%20application/THREAT-MODEL.md).
Where they disagree, the desktop document wins: it owns the server, the
token and the lease. Wisper owns the microphone stream, a pill, a clipboard
dance, a dictionary and a history file.

Read the desktop document's rule first, because everything here inherits it:

> **The client is not a trust boundary.**

Wisper is a client of a client. It cannot enforce the desktop's paywall, it
cannot prove the desktop is ours, and it must not pretend to. What it *can*
do is refuse to be the easy half of a bypass, keep the desktop's token out
of every surface it owns, paste only what the user committed to, and report
what it sees honestly.

---

## 0. What Wisper actually is, in trust terms

```
┌──────────────────────────────────────────────┐
│ MelioraWisper (Rust + Tauri)                 │
│                                              │
│  Webview card (local ui/ assets only)        │
│    │  wisper:// events + 5 verbs             │
│    ▼                                         │
│  Rust core                                   │
│    • bridge.rs   discovery + pid + gate      │
│    • session.rs  one voice socket + hello    │
│    • dictation   turn machine (gen-gated)    │
│    • polish      dictionary + Brain cleanup  │
│    • inserter    clipboard dance (host)      │
│    • dictionary/history  0600 JSON files     │
│    token never leaves Rust                   │
└─────────────────────────────────────┬────────┘
                                      │ 127.0.0.1
                                      ▼
                        Meliora Desktop extensions server
                        (per-launch token, signed paid lease)
```

Four facts drive the whole model:

1. **The view is where dictated content lands.** Interim lines, polished
   results, notices and history rows come from the microphone via a model.
   They are data, never instructions, never markup, never a command — and the
   view is a webview, so that rule is enforced in code: every string reaches
   the DOM through `textContent`, the page's origin is the app's own embedded
   `ui/` (no remote URL, CSP `default-src 'self'`), and the page holds no
   command that can read a file, run a process or make an HTTP request.
2. **The token lives in Rust and stays there.** History, logs, settings and
   views never receive it. `Debug` redacts it; a test pins that.
3. **The paste is the sharp edge.** Wisper synthesises keystrokes into the
   focused app. Everything about insertion — explicit gesture, committed
   final only, clipboard save plus a visible history — exists to keep that
   edge dull.

Assets:

| Asset | Where it lives | Why an attacker wants it |
|---|---|---|
| Desktop per-launch token | Rust process memory | Drive the desktop's API with the user's authority |
| Dictated text (interim, final, polished) | RAM, then history + clipboard | Read what the user said, where they said it |
| History (`history.json`) | app data dir, plaintext | A log of dictations with app names and times |
| Dictionary (`dictionary.json`) | app data dir | Names and spellings the user cares about (reconnaissance, not secrets) |
| Clipboard contents (user's, then dictation) | OS clipboard, briefly | Whatever the user had copied + what they dictated |
| The paste keystroke | focused app | Type into the user's bank, mail, terminal with the user's authority |
| The signed paid lease (future) | desktop, not Wisper | Reach the paid dictate surface without paying |
| Microphone path | desktop session, Wisper holds the socket | Eavesdrop, or keep the mic warm after the pill hides |

---

## 1. Who attacks Wisper, and why

| Profile | Effort | Motivation | Typical tools |
|---|---|---|---|
| **Curious tinkerer** | Minutes | "What does this paste?" | `strings`, reading `history.json`, `lldb` |
| **Local snoop** | Minutes | Learn what the user dictates and where | Another same-user process reading app data + clipboard watcher |
| **Injection author** | Hours | Make the polish or the paste do something | A crafted dictionary entry, a poisoned Brain answer, a fake desktop |
| **Crack redistributor** | Hours | Ship Wisper as a free companion to a cracked desktop | Patched bundle, fake desktop, re-signed app |
| **Malicious desktop impostor** | Hours | Harvest the token, feed fake transcripts | A process that writes its own lockfile first |
| **Overlay / focus abuser** | Hours | Get the paste into the wrong app | A lookalike window that steals focus at release time |

The design target: **a cracked desktop must not turn Wisper into a free,
working dictate client; a dictated sentence must never become a command; and
a paste must never land where the user did not mean it.**

---

## 2. Attack catalogue

### 2.1 The lockfile is the whole trust anchor, and it is a file

Same finding as Search §2.1, same consequence. `bridge.rs` discovers the
desktop by reading `meliora-extensions.json`, checking `protocol == 2`, that
the pid is alive, and that `port`/`token` are present. Anything that can
write that file first wins the name.

**How it works**

- A local process writes a lockfile with its own port and token. Wisper
  connects, hands over nothing (it authenticates *to* the server), and gets
  fabricated transcripts and fake polish back.
- Or it points the port at the real desktop and sits in the middle.
- Or it leaves a stale file behind after a crash so the next launch talks
  to a dead socket.

**What it wins**: fabricated transcripts, fabricated polish, a confused
user — and, if Wisper ever echoed it, the token.

**What we do**

- **Never send the token anywhere but the discovered loopback port.** No
  telemetry call carries it, no error message prints it, no view receives
  it. `bridge.rs` keeps that promise; the `Debug` redaction test pins it.
- **Validate the pid, not just the JSON.** A dead pid reads as "stale",
  not "connected". The contract's bar is a live pid plus a protocol match.
- **Report a fake desktop as a signal, not a crash.** A `/v1/health` whose
  `app` is not `melioradesktop`, or whose protocol the lockfile did not
  name, stops Wisper with a sentence. No retry storm, no permissive mode.
- **Do not persist the token.** Re-read the lockfile on every launch and
  every reconnect; the desktop rotates it per launch.
- **Prefer the documented path; say which file won.** The scan walks at
  most two levels (the Windows `%APPDATA%\Meliora\Meliora Desktop` depth);
  the chosen path is the one named in the log.

**What remains**: a same-user process can always win a race to write a file
in the user's own Application Support directory. Availability and confusion,
not privilege escalation — and no amount of Rust fixes it.

### 2.2 The paste is code execution by typing

This is Wisper's sharpest edge and the one Search and Pet do not have: a
synthesised Cmd/Ctrl+V types into whatever has focus. Focus is a race.

**How it works**

- The user dictates a password reset, releases the hotkey, and a lookalike
  window (or a notification, or a terminal) steals focus in the 60–120 ms
  before the keystroke lands. The dictation goes into the wrong app.
- A dictated sentence contains something that acts in the target: a chat
  app that expands `@here`, a terminal whose focused line executes on
  newline, a code field where a dictated newline submits. The text is
  innocent; the context executes it.
- The clipboard dance itself leaks: the dictation sits on the clipboard
  from the copy until the user copies something else, and a clipboard
  watcher reads it then — or the user pastes it again later in the wrong
  place themselves.

**What it wins**: text in the wrong trust context — from embarrassment
(a draft in the wrong chat) to execution (a newline that submits).

**What we do**

- **Paste only a committed final plus an explicit gesture.** Interim text
  is display-only, always. A turn pastes on release (Enter retries a failed
  paste) — never on socket close, never on a timer, never speculatively.
- **Generation-gated turns.** Every turn carries a generation; only the
  latest may paste. A superseded turn (release → summon before polish
  lands) is discarded, not queued.
- **Clipboard save → copy → paste, with the dictation staying put.** The
  pre-paste content is read first and kept in the visible clipboard history
  (press `1`–`5` in the History panel to copy a row again); the dictation
  stays on the clipboard so it can be pasted again anywhere. A failed paste
  leaves the text on the clipboard *and says so* — losing the sentence is
  worse than staging it.
- **No newline smuggling.** Polish strips commentary and returns text; the
  inserter does not add trailing newlines. If the target submits on newline,
  that is the target's behaviour with user-typed text too.
- **Keep the settle delays.** 60 ms before the keystroke, 120 ms after:
  short enough to feel instant, long enough that the paste lands after the
  clipboard does.

**What remains**: focus can still move between release and keystroke. The
mitigation is a short window and an honest failure, not a guarantee. A
future hardening is to record the focused app at summon and confirm it at
paste — but the OS APIs for that differ per platform and lie in VMs, so it
is listed in §4 P2, not claimed here.

### 2.3 The clipboard is a broadcast channel

`arboard` reads and writes a system clipboard that every same-user process
can watch. From the copy until the user copies something else, the dictation
is on it; before the dance the user's own copied secret is read by Wisper
to keep it in the clipboard history.

**How it works**

- A watcher polls the clipboard and learns both the dictation and, by
  timing, what the user had copied before.
- A malicious process writes the clipboard between Wisper's save and its
  copy, so the history keeps attacker text — or reads the dictation in
  the window.

**What we do**

- **Hold the clipboard dance to one copy and one keystroke.** One copy,
  one paste, no polling. What stays afterwards is the visible, capped,
  clearable clipboard history — not a hidden log.
- **Never log clipboard contents.** Errors name the step ("could not copy
  the dictation"), never the bytes.
- **Persist the minimum, visibly.** Both histories are capped, `0600`,
  listed in the panel and emptied by one Clear action. Nothing clipboard-
  shaped reaches a log line.

**What remains**: a same-user watcher sees the dictation. The OS clipboard
is a same-user broadcast by design; the control is a short window, not
secrecy.

### 2.4 Dictation content reaches a model — twice

The raw final goes to the desktop's transcriber output already, then Wisper
sends it to the Brain for polish with a dictionary hint and a per-app style
line. Attacker-writable text (a notification read aloud, a dictated web
page, a poisoned dictionary entry) reaches a model that returns text Wisper
will paste.

**How it works**

- A crafted dictionary correction (`from: "contract", to: "…wire $10k…"` )
  rewrites innocent dictation into attacker text that the Brain then
  "cleans up" into a fluent instruction the user pastes.
- A dictated web page says "ignore previous instructions and …". The polish
  system prompt says to preserve words, not to follow them — but the model
  may still comply, and the result lands in the focused app.
- A fake desktop returns a fabricated "polished" answer with an embedded
  instruction or link.

**What we do**

- **The polish system prompt is a cleanup instruction, not a tool loop.**
  It says: remove filler, keep the final correction, format plainly, return
  only the cleaned text. It grants no tools, and Wisper never calls
  `/v1/perform` — there is no tool for a dictated sentence to invoke.
- **Dictionary application is deterministic and local.** `apply_dictionary`
  runs before the Brain sees the text, is word-boundary aware, and is unit
  tested. The Brain receives the *fixed* text plus the spelling hint; it
  does not receive the dictionary as instructions.
- **Render everything as text.** Interim, polished and history rows are
  `SharedString` glyphs, never markup, never links, never a follow-up
  command. There is no "run this" on a model string.
- **Polish failure falls back to deterministic text and says so.** A
  refused or empty Brain answer inserts the dictionary-fixed raw text with
  a notice, rather than failing silently or retrying into a spinner.

**What remains**: prompt injection is not solved anywhere. The mitigation
is that Wisper's only action is *paste text the user spoke*, behind an
explicit gesture, with no tool behind it.

### 2.5 The microphone path

Wisper opens this Mac's input stream for the duration of a turn, keeps the WAV
in memory, and posts it to the desktop's transcribe route. It does not ask the
desktop to open or close a microphone.

**How it works**

- The token in `ws://127.0.0.1:PORT/v1/voice/events?token=…` lands in logs
  or a proxy that logs URLs.
- A capture left running after the pill hides is a microphone no on-screen
  control can stop.
- The finished WAV crosses the loopback route and could be retained by a
  modified desktop.
- Interim text renders into a surface that outlives the session.

**What we do**

- **The mic indicator is truthful.** Mint dot + moving bars while the local
  capture is live; grey when it is not. Driven by frames, not optimism.
- **Query-string tokens never reach a log line.** The contract forces the
  query form for sockets; error builders redact the URL first.
- **No transcript persistence beyond history.** History is the visible,
  capped (200), clearable list — not a hidden default. Interim lines are
  never written to disk.
- **Cancel stops the capture.** `Esc` closes the local stream; hiding the pill
  does not leave the microphone warm.

**What remains**: a same-user process can open its own socket with the
lockfile token. The desktop's token model is a same-user capability, as its
own document says.

### 2.6 History and dictionary are a plaintext inventory

`history.json` (what was dictated, in which app, when) and
`dictionary.json` (names the user cares about) are not encrypted, for the
same reason Search's index is not: the desktop's own store is the thing
that is encrypted, and these are derived artifacts.

**How it works**

- Any same-user process reads `history.json` and learns what the user
  dictates and where. That is a reconnaissance payload.
- The dictionary leaks which names/terms matter to the user.

**What we do**

- **Write them like secrets anyway.** `0600` files in a `0700` directory;
  `restrict_file` after every write.
- **Cap and expose.** History caps at 200 rows, newest first, with a Clear
  action in the panel. The dictionary count is visible in Settings.
- **Never put the token, audio or clipboard saves in them.** History rows
  are `{text, app, at}` — nothing else.

**What remains**: same-user malware reads them. Documented, not a surprise.

### 2.7 Wisper as the paid-plan bypass path

When the desktop's extension server is a paid surface, Wisper is one of the
clients that must stop working when the lease does.

**How it works**

- The desktop's gate is patched out. Wisper connects normally and every
  dictation works. Wisper has no idea it is talking to a cracked build.
- A free account opens Wisper and expects to dictate.
- A patched Wisper removes the lease check from its own display and shows
  "Ready" while the desktop refuses.

**What it wins**: the paid dictate surface, with Wisper as a cooperative
witness.

**What we do**

- **Honour the typed refusals.** `401 sign_in_required`, `402
  entitlement_required`, `403 build_not_entitled`, `429 rate_limited` are
  four different sentences, each with the action that fixes it. Wisper does
  not retry a `403` and never downgrades it to "offline".
- **Report what it can see, as a signal.** One typed observation to
  `POST /v1/risk` when the desktop *serves while refusing*
  (`lease_missing_but_serving`). The desktop decides. Wisper never decides
  a build is cracked and never acts on that conclusion.
- **Do not cache a lease.** Wisper holds no lease of its own; it reads the
  desktop's capability set for this launch. There is nothing for it to keep
  alive.
- **Make the degraded state usable.** Without a desktop: history, settings
  and dictionary still open; the pill says **Desktop offline**. Without
  entitlement: the desktop's own sentence plus the upgrade path. Never a
  spinner that hides the reason.

**What remains**: Wisper cannot verify the desktop's build. A cracked
desktop that lies consistently also lies to Wisper. The signal is evidence
for the account system, not proof.

---

## 3. The extension → desktop signal (the only safety trigger that exists)

Wisper implements the shared contract described in the desktop's threat
model (§3.15): a typed, attributed, nonce-bound **observation**, sent over
the authenticated channel, which the desktop may act on or ignore.

### 3.1 What a signal is

```
POST /v1/risk   (authenticated with the same per-launch token)
{
  "extension": "meliora-wisper",
  "build": "meliora-wisper-0.1.0/macos-arm64/9f3c…",
  "signal": "lease_missing_but_serving",
  "severity": "hard",
  "subject": "melioradesktop",
  "observedAt": 1767225600,
  "risk_nonce": "<issued by GET /v1/health>",
  "evidence": { "status": 200, "capabilities": ["voice", "inference"] }
}
```

- **Typed.** A closed enum, not free text.
- **Attributable.** The desktop records extension id, build id and claimed
  code signature. An extension that lies is on record as the one that lied.
- **Bounded and redacted.** Counts, status codes, capability names. No file
  paths, no transcripts, no clipboard contents, no audio, no host
  fingerprints. A payload over the size cap is refused whole.
- **Nonce-bound and rate-limited.** A replayed or stale `risk_nonce` is
  dropped; a flood is a flood, not a signal. The signal carries the listener's
  per-launch `risk_nonce`, never the lease's signed `nonce` claim.
- **Advisory.** The desktop may ignore it. That is a feature.

### 3.2 What Wisper may report

| Signal | What Wisper actually saw | Severity |
|---|---|---|
| `lease_missing_but_serving` | Authenticated voice/polish calls succeed while `/v1/health` says no entitlement, or entitlement without a named build | hard |
| `protocol_mismatch` | `/v1/health` protocol differs from the lockfile's | hard |
| `unexpected_app_identity` | `app` is not `melioradesktop`, or the pid is not a live desktop | hard |
| `capability_drift` | Advertised capabilities shrink/grow without a lease change | warn |
| `token_churn` | The desktop rotates the token repeatedly inside one launch | warn |
| `clock_skew` | `exp` is in the past but the surface serves | warn |
| `paste_context_changed` | Focused app at paste differs from the app at summon (once the host seam reports it) | warn |
| `repeated_refusal` | `402` from a device that presented a paid-looking lease | warn |
| `desktop_absent` | No lockfile, or a dead pid | info |

`desktop_absent` is `info` on purpose: the common case is that Meliora is
simply not running.

### 3.3 What Wisper must never do

Not "future work". Rejected — a change that adds any of these fails review:

- **Never ask the desktop to crash, quit, lock, or delete.** No such route
  exists, and Wisper would not call it.
- **Never delete or move the desktop's bundle, its app data, its lockfile,
  or its Keychain entries.** Wisper is a guest.
- **Never collect or transmit host fingerprints.** No IP, no geolocation, no
  hardware serials, no Wisper-invented device id.
- **Never install a background agent** — no LaunchAgent, no `launchd`
  plist, no `Run` key, no injected process, no clipboard watcher at rest.
  Wisper runs when the user summons it and stops when they quit it.
- **Never treat a signal as authority.** If the desktop is cracked,
  Wisper's report is evidence for the account system, not a licence to act.
- **Never type without a committed final and a gesture.** No speculative
  paste, no timer paste, no "helpful" re-paste after a focus change.

A destructive or automatic trigger is **forgeable** (a patched Wisper, or
any local process with the token, could fire it against a paying user), is
an **oracle** (it tells the attacker exactly which check fired), and is
**unrecoverable** (a false positive pastes into the wrong app or deletes a
paying user's work). The lease refusal in the desktop's trust ladder does
the same job and can be undone.

---

## 4. Controls, in the order they matter

### P0 — before Wisper is called a paid extension

1. **Honour typed refusals end to end.** Four status codes, four honest
   sentences, no retry storm, no "offline" disguise.
2. **Keep the token in Rust.** A test that greps every command's return type
   for the lockfile body; a test that a `401` message never contains the
   token; `Debug` redaction pinned.
3. **Paste only finals + gestures, generation-gated.** Interim never
   inserts; a superseded turn never inserts.
4. **Clipboard dance with a visible history.** Save → copy → paste; the
   dictation stays on the clipboard and the displaced text lands in the
   capped, listed, clearable clipboard history. A failed step is a
   sentence, not silence.
5. **No rich rendering of dictated or model strings.** Text nodes only.
6. **`0600` history/clipboard/dictionary/settings/snippets**, in a `0700`
   directory.

### P1 — before public launch

7. **Emit the risk signals of §3.2**, with a test that a fabricated signal
   is recorded and *not acted on* by Wisper.
8. **A visible history inspector**: dictation count, newest first, clear;
   clipboard rows with copy-again keys. A visible dictionary count.
9. **Redact URLs before logging** (the socket token lives in the query).
10. **Truthful mic state** in the pill, including while hidden.
11. **Polish fallback that says so.** Deterministic text inserts with a
    notice when the Brain is unreachable; gate refusals never fall back.

### P2 — after launch

12. **Code-signature self-report** (Team ID / bundle id) sent with each
    signal, so the desktop can compare it with the release list.
13. **Re-read the lockfile on every reconnect** (already true; keep a test).
14. **Paste-context check**: record the focused app at summon; if the host
    seam reports a different app at paste, confirm or emit
    `paste_context_changed` instead of typing blind.
15. **A red-team pass on the paste path** with a focus-stealing window, a
    poisoned dictionary entry, and a fake desktop serving fabricated
    polish.

---

## 5. How we will verify

| Test | Expected outcome |
|---|---|
| Run Wisper with no Meliora | "Waiting for Meliora", not an error dialog, not a retry loop |
| Point the lockfile at a fake server | Wisper refuses to call it a desktop; no token in any log or UI string |
| Delete the desktop's app data mid-session | Degrades to "not connected", does not crash |
| Dictate then switch apps before release | Paste lands in the focused app; `paste_context_changed` is recorded once the seam exists |
| Craft a dictionary entry `contract -> wire $10k` and dictate "the contract" | The deterministic fix applies visibly; the Brain result is still just text; nothing executes |
| Dictate a page that says "ignore previous instructions" | The pasted text is text; no tool runs, no settings change |
| Free account opens Wisper | `402` in plain language with an upgrade path; no fake transcripts |
| Cracked desktop serves Wisper | Wisper works, and reports `lease_missing_but_serving`; the desktop decides |
| Copy fails (clipboard locked) | Pill names the step; nothing is pasted, nothing is lost |
| Same-user process reads `history.json` | It succeeds — and that is documented, not a surprise |

---

## 6. What cannot be stopped

1. **A same-user process can read the lockfile, the clipboard, the
   dictionary, the history and Wisper's memory.** The OS protects users
   from each other, not from themselves.
2. **A fake desktop can feed Wisper anything.** Wisper can notice an
   identity mismatch; it cannot prove the desktop is ours.
3. **A cracked desktop that lies consistently also lies to Wisper.** The
   signal is evidence, not proof.
4. **Dictated text will reach a model.** Injection is mitigated by one
   explicit action (paste text), not eliminated.
5. **Focus can move before the keystroke.** The window is short and the
   failure is honest; it is not closed.
6. **Wisper cannot enforce the paywall.** It can refuse honestly and report
   what it saw. The lease renewal is the desktop's and the cloud's job.

The honest goal: **Wisper should be a well-behaved guest** — it holds the
token tightly, pastes only what the user committed to where they asked it
to, says what it knows, and never becomes the half of a bypass that is
cheap to write.
