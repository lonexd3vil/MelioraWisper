# The Tauri port

The pill used to be drawn with iced. It is now a Tauri window: the same turn
machine and the same desktop contract, with the card as HTML, CSS and one
canvas. This note records what moved, what deliberately did not, and what a
human still has to check.

## What stayed

Everything that is not a pixel. `src/core` is untouched — discovery file, pid
check, health gate, voice socket, dictation generation counter, polish prompt,
dictionary, snippets, clipboard and dictation history. The hotkey parser, the
recorder's meter, the frontmost-app cache and the paste keystroke in
`src/host.rs` are the same code; the tray item is the only thing in that file
that changed owner.

## What moved

| Was | Is |
|---|---|
| `src/ui_iced/mod.rs` — the pill, its four shapes, the tape, the hits | `ui/index.html`, `ui/pill.css`, `ui/pill.js` |
| `src/ui_iced/wave.rs` — the tape's geometry | the tape in `ui/pill.js` (same columns, slice, folding) |
| `src/ui_iced/host_adapter.rs` — iced handle → window handle | `host_window()` in `src/main.rs` (Tauri handle → the same `HostWindow`) |
| `install_tray` in `src/host.rs` (the `tray-icon` crate) | `install_tray` in `src/main.rs` (Tauri's tray, same glyph) |
| `tray_icon()`/`glyph_sample()` in `src/host.rs` | `src/tray.rs` (`tauri::image::Image` instead of `tray_icon::Icon`) |
| the popover drawn by the pill window | `ui/menu.html` in its own small window |

## The seam

Rust decides, the page draws.

- Rust → page: `wisper://event` (the `UiEvent` enum, serialized with a `kind`
  tag), `wisper://hover` (a bool from the cursor poll) and `wisper://notice`
  (a sentence Rust chose: nothing to paste, history cleared, settings not
  ported).
- Page → Rust: five commands and nothing else — `ready`, `card(width, height)`,
  `gesture(verb)`, `menu(item)`, `quit`. The verbs are a fixed list:
  `dictate`, `press`, `release`, `toggle`, `commit`, `discard`, `history`,
  `settings`, `clear`.
- The page never receives the desktop's token, a file path, or a command that
  touches the system. Paste and tray work happen in Rust, on the strength of
  what the core reported — a page cannot ask for a keystroke.

`card()` is how the window follows the card: the page measures what it drew and
asks for that size, and Rust resizes the frame and re-runs the Dock-aware
placement. Growing resizes at once; the page delays the shrink until its 200 ms
tween has landed.

## What is not ported

The Settings/History window (§5 of `docs/ui-spec.md`). The pill and the menu
still answer "Settings are moving to the new window", exactly as the iced build
did. `core` stays under `#[allow(dead_code)]` in `main.rs` for that reason.

## Building without the Tauri CLI

The CLI is not required and is not installed:

```sh
cargo build --release        # the binary, with ui/ embedded
./build.sh --mac             # the .app, assembled by the script
```

`tauri-build` embeds `tauri.conf.json` and `ui/` at compile time, so the bundle
needs no resource directory and no `tauri` command. `bundle.active` is `false`
in the config: `build.sh` owns the `Info.plist` (`LSUIElement`,
`NSMicrophoneUsageDescription`) and the ad-hoc signature, as before.

## What a human has to check

A headless build cannot see a window. Not verified here: that the transparent
frame paints the card without a rectangle behind it, that hovering expands the
card and leaves no click-eating margin, that the tape moves with a real voice,
that the popover lands under the menu-bar item, and that a paste lands in a
third-party app. Those need the machine, a microphone prompt, and a real app to
paste into.
