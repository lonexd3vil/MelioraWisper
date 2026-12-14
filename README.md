# MelioraWisper

Dictate anywhere. Press the summon hotkey, speak, release — clean, formatted
text lands in whatever app has focus.

**Rust + Tauri** — the pill is a transparent, always-on-top window whose card is
`ui/`: HTML, CSS and one canvas, rendered by the platform's own webview
(WKWebView on macOS, WebView2 on Windows), with no bundler, no npm step and no
remote origin. Rust owns the microphone, the desktop bridge, the hotkey, the
menu-bar item and the paste keystroke; there is no second speech engine:
Wispr records locally, then sends the finished clip to Meliora Desktop for
transcription and the polish model over the loopback extensions API
(`meliora-extensions.json`, protocol 2, per-launch token). This app captures
and renders; the desktop decides and speaks.

> **Status: the end-to-end loop works.** Discovery, the health gate, the voice
> session, interim/final transcripts, Brain polish, dictionary + per-app
> style + snippets, clipboard insertion with clipboard history, dictation
> history and the risk signal are all wired to the real contract shapes. The
> pill is a small notch: 68 × 20 at rest, 212 × 34 with the options out on
> hover, a 300 × 44 waveform capsule with ✓ and ✕ while recording, 244 × 56 for a
> notice. A human on macOS still needs to accept
> the microphone prompt for Wispr, press the hotkey in a real app, and watch the
> paste land.

Wispr Flow parity, in Meliora terms:

| Flow does | Wispr does |
|---|---|
| Speak into any app | Hold **Ctrl+Space** — or a second chord you add yourself; both are changed in Settings — or tap it twice to keep recording hands-free; ✓ pastes into the focused field and keeps the text on the clipboard, ✕ discards |
| Cleans up while you speak | Interim text on the pill; final transcript polished by the desktop Brain (`POST /v1/inference/chat`): filler removed, punctuation, casing, numbers formatted |
| Spells names right | Personal dictionary (`dictionary.json`) applied before polish and sent as context, so `Liora`, `Unravler`, `Meliora` survive transcription |
| 100+ languages, whisper mode | Asks the desktop's own transcriber: whatever the desktop's voice session hears is what Wispr shows; no second language list is invented here |
| Per-app style, snippets | Per-app style rules (`styles.json`, e.g. terse in chat, formal in mail); snippet expansion (`snip` → full text) before insertion |
| History, retry | Every dictation persisted (`history.json`, text + app + time) with Reuse and Copy; a failed paste leaves the text on the clipboard, never lost |
| Live words while you speak | The pill shows partials while the microphone is open when the selected engine can answer them; the committed line always comes from the finished clip, so a partial is never pasted |
| Works offline-ish | Without a desktop it says **Desktop offline** and keeps history; without entitlement it shows the desktop's own `reason` and waits |

## Run it

```sh
cargo run
```

The pill sits on the Dock: its window is placed 10pt above the Dock's *measured*
top edge, so it reads as a notch on the Dock instead of a banner over the
desktop. It cannot sit on the display's bottom edge itself — the Dock owns a
higher window level and would draw over it, which is how the first build placed
a pill nobody could see. Hover it and the three options appear — dictate,
History and Settings, the last two carrying their names beside their icons.
The pill follows the pointer's display, so it is there whichever screen you
are working on, and it stays above other apps and on every Space.

Press and **hold Ctrl+Space** to dictate; **release to polish + auto-paste**
into the focused app. Settings → **Change** records a chord from your own
keyboard — the keystroke the window sees is the one the OS is asked to own — and
**Second shortcut** adds an optional second chord, because a laptop and a full
keyboard rarely share a comfortable one. Both live in `settings.json`
(`hotkey`, `hotkey2`); `MELIORA_WISPR_HOTKEY=fn` / `alt+space` /
`cmd+shift+space` overrides the primary for one run. **Tap twice** — press,
release, press again within 260ms —
and the mic stays open with the key up, hands-free; ✓ then pastes, ✕ discards.
The menu-bar item opens a menu — its Dictate starts hands-free too, like the
mic option on the hovered pill.
`Esc` discards, `Enter` retries a paste that failed, `⌘,` opens Settings,
`⌘H` opens History. Settings and History are **their own window** — the pill
never becomes a panel.

| Env | Effect |
|---|---|
| `MELIORA_WISPR_HOTKEY=alt+space` | override the primary summon chord for one run |
| `MELIORA_EXTENSIONS_LOCKFILE=/path/to/meliora-extensions.json` | use one explicit desktop discovery file |

### Build a bundle

```sh
./build.sh --mac          # dist/MelioraWisper.app (ad-hoc signed, LSUIElement)
./build.sh --mac --universal
./build.sh --windows      # dist/MelioraWisper.exe, built on Windows
./build.sh --dry-run      # print every step
```

The app is a menu-bar agent: no Dock tile, no `⌘Tab` entry. The macOS bundle
declares `LSUIElement` **and** the process sets the accessory activation
policy at startup, so the raw `cargo run` binary behaves exactly like the
shipped bundle — background only, with the tray icon and the pill as its only
surfaces.

### Release a build locally

```sh
./create-release.sh --bump patch --asset macos=dist/ASSET.zip
./create-release.sh --dry-run
./create-release.sh --self-test
```

It writes `releases/<version>/` — the assets, their `.sha256`, the notes and a
`updates.json` — plus `releases/updates.json` holding the history, in the
`meliora-updates/v1` shape shared by every Meliora repository
(`tool/updates_manifest.py`). Without `--asset` every file in `dist/` is taken
and its platform read from the name. Nothing is uploaded: this tree is what goes
to the release bucket, `releases/updates.json` first in the index's place and the
version folder as its own prefix.

That icon's menu is drawn by the app, not by AppKit: **Dictate**, **History**,
**Settings…**, **Clear history**, **Quit**. An attached `NSMenu` is not usable
here — macOS 27 reports the status item with a zero-height frame, so the menu is
presented above the top of the screen, invisible, and a click looks like it did
nothing. The popover is placed from the rect the click itself carries.

## How dictation flows

1. **Summon** — hotkey or tray. Wispr reads the discovery file, checks the pid
   is alive and `protocol == 2`, then asks `GET /v1/health`.
2. **Listen** — `POST /v1/voice/command {startVoice}`; `WS /v1/voice/events`
   streams `voiceLevel` (~60 Hz bars), `transcriptInterim`, `assistantPhase`.
3. **Release** — `stopVoice`; the committed line arrives as `transcriptFinal`.
4. **Polish** — dictionary + app style applied, then one
   `POST /v1/inference/chat {target: brain, stream: false}` with a cleanup
   system prompt. What the Brain returns is what gets pasted.
5. **Insert** — on a worker thread, so the GPU frame never hitches:
   clipboard saved → polished text copied → Cmd/Ctrl+V sent via `enigo` →
   dictation stays on the clipboard (paste it again anywhere) → displaced
   text kept in clipboard history → dictation appended to history. The pill
   shows **Pasted ✓** on its next summon — or **Pasted (basic cleanup)**
   when the Brain was unreachable and the dictionary-only text went in.
   A superseded turn (cancelled, or replaced by a newer one, while the
   Brain worked) never inserts — not even its fallback text.
6. **Gate closed** — `401/402/403` are four honest sentences (Sign in /
   Upgrade / Reinstall / Wait), never a spinner. The observation is also
   reported once as a `POST /v1/risk` signal; the desktop decides.

No audio and no API key ever cross this boundary in either direction: Wispr
receives meter values and text, and sends text. The per-launch token lives in
Rust (`core::bridge::Discovery` redacts it in `Debug`) and never enters the
view.

## User files (all `0600`, all editable while Wisper is closed):

- `settings.json` — hotkey chord.
- `dictionary.json` — words and `from → to` corrections the polish step
  applies and sends to the Brain as the spelling hint.
- `snippets.json` — `[{trigger, body}]`; dictating `addr` pastes the full
  address. A snippet is pasted, never run.
- `styles.json` — per-app tone (`{"Mail": "formal, terse"}`), appended to
  the polish instruction; `default` covers every other app.
- `history.json` — last 200 pastes, newest first, with a Clear action.
- `clipboard-history.json` — last 20 clipboard texts, newest first; row 0 is
  what is on the clipboard now. Same Clear action.

Layout

```
src/main.rs          builds the core, opens both windows, pumps core → page events
src/tray.rs          the menu-bar glyph, drawn as alpha coverage at runtime
src/host.rs          hotkey, Dock-aware placement, clipboard save/copy, paste
ui/index.html        the pill's markup: options, live tape, notice
ui/pill.css          the four shapes, ink and material
ui/pill.js           shapes, the tape canvas, gestures, core events
ui/menu.html         the popover under the menu-bar item
ui/base.css          tokens and the card both windows share
tauri.conf.json      window config: local assets only, no remote origin
src/core/mod.rs      EventSink / UiEvent, data_root / store_dir
src/core/bridge.rs   discovery + pid check + health gate + voice/inference calls
src/core/session.rs  single event socket, hello frame, risk signal
src/core/dictation.rs turn state machine (idle → listening → polishing → done)
src/core/polish.rs   cleanup prompt, dictionary + style application
src/core/inserter.rs  paste plan (clipboard dance + snippet expansion)
src/core/dictionary.rs personal word list, 0600 file
src/core/history.rs   past dictations, visible list + clear
src/core/clipboard.rs clipboard history, newest first, copy-again keys
src/core/snippets.rs  trigger → body, pasted never run
src/core/hotkey.rs   chord parsing, display label, settings persistence
docs/ui-spec.md      dimensions, tokens, states, keyboard
docs/bridge-notes.md which desktop routes are used, and which are not
THREAT-MODEL.md      what this app must never do, and why
```

## Tests and checks

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
./build.sh --dry-run
```

`cargo test` covers hotkey parsing, dictionary normalization, polish-prompt
assembly, snippet expansion, history capping, bridge protocol gating and token
redaction. A human still checks: the pill edge/seam/blur, the microphone prompt, one
paste into a real third-party app, and the four gate sentences.

## Platforms and releases

```mermaid
flowchart LR
    T([Push tag v1.2.3]) --> K{{signing-key}}
    K --> P[prepare]
    P --> M[build-macos]
    P --> W[build-windows-x64]
    M --> U[publish]
    W --> U
    U --> G[(GitHub release)]
    U --> B[(Signed update list)]
```

| Platform | What you get |
|---|---|
| macOS (Apple silicon) | `.app`, zipped |
| Windows 10/11 x64 | portable `.exe`, zipped |

**To release**

1. Raise the version in `Cargo.toml` and `tauri.conf.json` and commit it.
2. Tag that commit `v<version>` and push the tag. Nothing builds without a tag.
3. CircleCI builds both platforms, signs every file and publishes. If the
   signing key is missing or wrong, it stops before building.

**Project settings CircleCI needs:** `MELIORA_RELEASE_SIGNING_KEY`, a release
token (`TOKEN`), `R2_ACCOUNT_ID`, `R2_ADMIN_TOKEN` and `UPDATES_BUCKET`.

The Windows build is new: it compiles in CI but has not yet been walked through
on a real PC. Tests run on macOS only.

Builds are not notarised by Apple or code-signed for Windows, so the system
warns on first launch. The update signature is separate and protects updates.

## Listing in Meliora Store

How Meliora Whisper gets from a build to a Products entry in Global Admin. The full flow
for every kind of product is in the Project Meliora superproject's `releasing-products.md`.

1. **Release.** `./create-release.sh --version <x.y.z>` (add `--no-build` to reuse
   `dist/`) writes `releases/v<x.y.z>/` with the macOS and Windows build zips from `dist/`, a `.sha256` for each,
   `notes.md` and `updates.json`, plus the root `releases/updates.json`. A tag
   `v<x.y.z>` does the same on CircleCI and uploads it when the bucket variables
   are set (`R2_ACCOUNT_ID`, `R2_ADMIN_TOKEN` and `UPDATES_BUCKET`; the S3 key
   pair is derived from the Cloudflare token) and fails when any is missing.
2. **Upload** `releases/updates.json` and `releases/v<x.y.z>/` to the product's
   bucket (public base `https://assets.meliora-wispr.unravler.eu.org`). The **Add a product** modal can upload them
   too: Files & bucket → drop the folder.
3. **Add a product** (Products → Add a product):
   * Type **Extension**, platforms macOS and Windows, Storage bucket = the bucket from step 2.
   * Leave Download empty to take it from the latest release.
   * Media: upload the icon and banner; they are stored under
     `products/<slug>/icon/` and `products/<slug>/banner/`.
   * **Install** stays off: Whisper is downloaded as a zip.
4. **Check** the entry: the Versions list shows the release, and
   `./create-release.sh --verify` (where available) or `shasum -a 256 -c <file>.sha256`
   matches the published checksum.
