# Moving the UI from GPUI to iced

This is the port order for the iced rewrite. It is written before the code moves
so each step lands green on its own, and so a failed step is one revert.

## Where the port stands

The pill is the default binary and it is iced: `src/main.rs` runs
`ui_iced::update/view`, the tape geometry lives in `src/ui_iced/wave.rs` as pure
functions with tests, and `src/ui_iced/host_adapter.rs` converts an iced window
handle into the `HostWindow` that `host` takes. Verified on the machine, by
capturing the window directly (`screencapture -l <id>`):

- **Rest** — 68 × 20 capsule, mic glyph, at the bottom centre of the 300 × 64
  frame, window at layer 3 (always on top) above the Dock.
- **Hover** — the card tweens to 106 × 34 and the three glyphs unfurl (clock,
  mic, sliders), the hovered one taking a disc behind it.
- **Live** — 220 × 44, the mint dot, the tape (the resting arc until the meter
  produces a reading), ✓ and ✕.
- **Notice** — 244 × 56, a dot and wrapped lines; a failed turn shows the
  desktop's own sentence in red rather than a generic failure.

Not yet ported, and the reason `#![allow(dead_code)]` sits at the top of
`src/main.rs`: the Settings/History window. Selecting it from the pill or the
tray shows "moving to the new window" instead of opening a window, and the core
calls that only that window makes look dead from this binary. Its GPUI source
stays in `src/ui/` (uncompiled) until it is ported onto iced; remove the allow
with that port.

## What the spike proved

`src/bin/iced_spike.rs` (`cargo run --bin iced_spike`) answers the questions
that decide the shape of the port:

- iced 0.13 builds and links on this toolchain with `canvas`, `advanced` and
  `tokio`; the GPUI dependency still builds beside it, so both can coexist.
- A transparent, undecorated, always-on-top, non-resizable window comes up with
  `window::Settings { transparent, decorations: false, level: AlwaysOnTop }`,
  which is the pill's frame.
- `canvas` draws the tape column by column at the pill's size
  (`Path::rounded_rectangle` + `Stroke`), so the wave — the one part of the view
  with no widget equivalent — has a home.
- A 6-second launch produced no stderr and no panic; the process was killed by
  `timeout`, which means the winit event loop was running. This is a startup
  check, not a visual one.

## Where GPUI is actually load-bearing

The core (`src/core`, 4.6k lines) touches nothing graphical: it reports through
`EventSink` and `UiEvent`. That is what makes this port possible at all. The
coupling is in two places:

| Location | GPUI use | Replacement |
| --- | --- | --- |
| `src/ui/mod.rs` (2 065) | element tree, `with_animation`, custom draw | iced widgets + `canvas` |
| `src/ui/settings.rs` (1 145) | forms, scroll, tabs | iced widgets, one `Message` per field |
| `src/ui/menu.rs` (159) | popover menu | iced `overlay` / a second window |
| `src/ui/icons.rs`, `glyph.rs` (255) | `gpui::img` from rasterised SVG | `iced::widget::image` with the same bitmaps, or `svg` |
| `src/host.rs` (1 365) | `&gpui::Window` in 15 functions: placement, alpha, click-through, shadow | plain `raw_window_handle` passed in; iced exposes the same handle |

Everything else in `host.rs` — hotkey registration, tray, dock inset, clipboard
insertion, frontmost app — is already GPUI-free and moves unchanged.

## Order

1. **Take the window out of `host.rs`.** Replace `&gpui::Window` with the
   platform handle (`raw_window_handle::RawWindowHandle`) or a small
   `HostWindow` enum. The GPUI build keeps working by passing the handle GPUI
   already exposes. This is the prerequisite: without it, the iced app cannot
   reuse placement, click-through or shadow removal, and those are the parts
   that make the pill feel native.
2. **Split the crate into a library and bins.** `src/lib.rs` with `pub mod
   core; pub mod host;`, the existing `src/main.rs` as the GPUI bin, a new
   `src/bin/wisper_iced.rs` as the port. Both compile; nothing is deleted yet.
3. **Port the pill** (`Shape`, `Feature`, `Slice`, `Notice`, the tape and the
   folded columns) onto `canvas`, keeping `bar_edges`, `cap_top`, `centroid`,
   `reading`, `tone_of`, `arc_at`, `scroll_offset`, `push_slice` and
   `contour_of` as they are — they are pure and already tested.
4. **Port Settings**, one tab per commit, in the order a reader uses them:
   General, Dictionary, Snippets, History, Models.
5. **Port the tray menu** as an iced overlay, or keep the native menu if
   AppKit's is closer to the platform.
6. **Parity gate, on the machine, not in CI:** dictate into TextEdit, Mail and
   a terminal; hold-to-talk and hands-free; per-app polish; the clipboard dance
   and its history; hotkey rebind; multi-display placement; click-through in the
   rest state; the notch geometry at 1× and 2×; a 5-minute take; a refused
   hotkey; the desktop being absent.
7. **Flip the default binary**, then delete `src/ui` and the `gpui` dependency in
   two separate commits.

## Invariants the port must keep

- **The window is the card.** No second surface, no margin, no painted shadow;
  the drawn radius is the visible edge.
- **One state machine.** `SessionState` and `TurnPhase` already carry their
  payloads and a generation counter; the iced view projects them and never
  invents a flag of its own.
- **No second microphone.** Voice is the desktop's session; the UI only shows
  the frames it is given.
- **Insertion is the clipboard dance**, and the displaced text stays in visible
  history.
- **Redraw only when something changed.** The GPUI view animates three
  properties; the iced port should use `Subscription` ticks only while a turn or
  a transition is live, and otherwise sleep.

## Why this is staged rather than one commit

A 3 500-line visual rewrite cannot be verified from a headless run. Landing it
in one pass would put the product's only surface in a state nobody has seen,
which is the opposite of the brief ("no janky UI, nothing glitched"). Each step
above is reversible, and the old UI keeps working until step 7.

## GPUI is gone

`src/ui/` — the GPUI pill, the Settings/History window, the rasterising glyph
cache and the SVG set — is deleted, along with the `gpui` dependency and `image`
and `resvg`, which only those files used. `src/bin/iced_spike.rs` went too: the
pill it proved is the pill that ships.

The host lost 27 functions with it. They were not dead by accident: every one
existed because GPUI cached a display's backing scale across a screen crossing,
owned the app's hide, or needed a popup panel to be ordered out around Settings.
iced has none of those problems — it does not cache a scale behind the app's
back, hiding a window is `window::change_mode`, and the Settings window is not
ported yet — so the whole crossing and panel dance went.

Two things were kept by wiring them rather than deleting them: the pointer
display is re-read on every summon, so the notch follows the eyes across
monitors, and `host::place_at_pointer` still measures the Dock's inset instead of
guessing a clearance.

`#[allow(dead_code)]` is now scoped to `mod core;`, which is where the unported
Settings/History helpers live. The pill and the host are checked for dead code
on every build.
