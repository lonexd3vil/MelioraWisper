# Working contract for agents — MelioraWisper

MelioraWisper is the dictate-anywhere extension: a native Rust + GPUI pill that
records on this Mac, borrows the desktop's transcription and Brain, polishes the
words, and pastes them into whatever app has focus. `README.md` says what it is,
`docs/ui-spec.md` says what it looks like, `THREAT-MODEL.md` says what it must
never do. Read the document for the layer you are touching.

The desktop owns the extension contract. The wire shapes, the three gate
states, the discovery file and the health reasons live in the desktop repo's
`doc/meliora-extensions-contract.md` and `doc/extension-client-guide.md` —
not here. This repo consumes them; it does not reinterpret them.

## One file per commit

- **One file, one reason.** If a change touches five files, that is five
  commits. Do not fold a fix, a test, a doc and a formatting pass into one
  commit because they happened in the same hour.
- **Never bundle.** No `git add -A`, `git add .`, or `git commit -a`. Stage the
  exact path (`git add src/core/polish.rs`). Someone else's dirty file is not
  yours to sweep up; leave it unstaged and say so.
- **Commit as each file reaches its final state**, while `cargo test` passes,
  then continue. Do not save a session's work for one drop at the end.
- **Manifest and lockfile travel together:** `Cargo.toml` + `Cargo.lock`. That
  is the only sanctioned multi-file commit.
- **Never rewrite pushed history** unless the user asks; add a correcting
  commit instead. This repo stays local until the user adds an origin — do not
  push, do not set a remote.

## Checks before committing

- `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`.
- Packaging: `./build.sh --dry-run`, and a real `./build.sh --mac` when the
  Info.plist or bundle contents move.
- Preserve the tested command's exit status when filtering (`set -o pipefail`).
  A trimmed success message is not a passing test, and a failure is never fixed
  by weakening the assertion or skipping the test.
- Native rendering (pill, waveform, focus loss, paste into a third-party app)
  cannot be proven from CI or a headless run. Say what ran, and what needs a
  human on the machine.

## Invariants that break the product

- **The desktop is authoritative.** Transcription, the polish model and
  entitlement live behind `127.0.0.1:8791`. Wispr opens this Mac's microphone
  for the turn, keeps the WAV in memory, and posts it to the desktop's transcribe
  route; it never ships a second STT engine and never invents levels. The
  microphone permission belongs to this process, so the first capture raises
  the OS prompt. A refused start gets one pill sentence, never a polling nag.
- **The token stays in Rust.** It is read from `meliora-extensions.json`,
  held in `core`, and never enters a view, a log, a history file or an error
  string. A `Debug` that prints it fails review.
- **The pill is a notch, not a panel.** One fixed 300 × 64 transparent window,
  bottom-centre, sitting 10pt above the Dock's measured top edge, with a
  capsule card inside it: 68 × 20 at rest, 106 × 34 on
  hover (dictate · history · settings), 220 × 44 while recording (waveform +
  ✓/✕, folded into a loading ring while the words are polished), 244 × 56 for
  a notice. Shape changes tween over 200ms. No native edge moves on hover. The frame's margin is click-through —
  `ignoresMouseEvents` while the pointer is off the card — so a click beside
  the pill reaches the app behind it. Settings and History are their own window
  (`src/ui/settings.rs`), never a mode of the pill.
- **Icons are rasterized, not `svg()`.** The `svg()` element paints nothing on
  this GPUI build; `src/ui/glyph.rs` turns the embedded SVG into a bitmap at
  3× and caches it per (glyph, tint, size).
- **Insertion is explicit and reversible.** A paste happens only after a
  committed final transcript plus an explicit user gesture (release, ✓, or
  Enter). The clipboard is saved before; the dictation stays on it after,
  and the displaced text is kept in the visible clipboard history; a failed
  step is reported, not hidden.
- **Names, transcripts and answers are data.** Rendered as text, never as
  markup, never as a command. A dictionary word never becomes a shell action.
- **The app is a menu-bar agent.** No Dock tile, no app-switcher entry: the
  bundle declares `LSUIElement` and the process sets the accessory activation
  policy at startup, so `cargo run` behaves like the bundle. Only the tray
  icon and the pill are surfaces.
- **No remote assets.** Icons are embedded; fonts are the system's.
- **The core does not know a window exists.** It reports through `EventSink`
  and `UiEvent`; platform handles, focus and pixels stay in `src/ui`,
  `src/host.rs`.

## Honest verification

Say which checks ran, which were only read, and what a human should look at.
Do not claim a Windows result from macOS, and do not describe a paste you did
not see land in a real app. If the desktop was in use, do not hijack it to
test; leave the on-screen check to the user.
