# MelioraWisper — UI spec (GPUI)

The reference for the surface as built. The numbers are load-bearing: the
native window and the painted card have to agree. They live in
`src/ui/mod.rs` (`WIDTH`, `PILL_HEIGHT`, `PANEL_HEIGHT`, `TOTAL_HEIGHT`,
`GAP`, `RADIUS`).

## 1. The two shapes

| | Pill | Panel |
|---|---|---|
| Window size | 440 × 96 pt | 440 × 498 pt (pill + seam + 392 panel) |
| Radius | 48 (a capsule) | 48 (shared) |
| Contents | interim line + mic dot + level bars + footer | transcript / polish result / history / settings |
| Placement | centred horizontally on the primary display, top at 14% of its height | same top-left; grows downward |

One width in both states. The top edge is placed once at launch; expanding
does not move it. Settings and History share the panel window — never a
second window that could get lost behind the focused app.

The window itself is blurred. The native content view is rounded to 48pt so
GPUI's blur is clipped to the card edge rather than showing a square corner.
The pill and the panel are painted as two rounded rects separated by a 10pt
seam, so the seam shows blurred desktop and the drawn radius is the window's
visible edge. No painted drop shadow; hover is a white wash (10/255),
selection a white wash (20/255), never an outline.

## 2. Material and ink

- One card tint, painted on both shapes with the same two-stop vertical
  gradient: `#050508` at 94% to `#1c1c23` at 95%, over GPUI's native blurred
  window. The 1pt hairline rim (`rgba(255,255,255,0.075)`) is the edge.
- Ink `#f1f2f7`, ink-2 `#b7bac4`, ink-3 `#858994`. Mint `#8fe3c6` is the live
  state (listening dot, level bars); amber is a notice, red is a refusal.
- Font: SF Pro Text on macOS, Segoe UI on Windows — system only, no bundled
  font. Interim 20pt, footer 10.5pt, keycaps 9.5pt.

## 3. The pill

- At rest: one row, 24pt inset, interim line left, 14pt mint dot right while
  listening (grey while idle), five level bars under the line at ~62 Hz.
- Footer: phase + status left (`listen · Ready — hold hotkey and speak`),
  hotkey label right, detail line under (`Registered system-wide` or the
  desktop's refusal sentence verbatim).
- While listening the dot is mint and the bars move; in `think`/`respond`
  the bars settle to 0 — audio is not the thing to react to then.

## 4. States

| State | Panel |
|---|---|
| Pill | field + mic dot + footer, nothing else |
| Transcript | interim line live; polished result auto-pastes on arrival and the pill hides — Enter only retries a failed paste; a fallback insert toasts “basic cleanup” instead of ✓ |
| History | last 200 pastes, newest first, each with app + time; clipboard rows with `1`–`5` to copy again; Clear empties both |
| Settings | hotkey editor, auto-polish switch, per-app style rows, dictionary count |
| Closed | the desktop's own `reason`/`error` sentence, never a spinner |

## 5. Keyboard

| Key | Action |
|---|---|
| hold hotkey | start dictation (desktop `startVoice`) |
| release hotkey | stop, polish, stage the paste |
| Enter / Insert | paste the staged text now |
| Esc | cancel the turn (stops the mic, pastes nothing) |
| hold hotkey | start dictation (desktop `startVoice`) |
| release hotkey | stop the mic; the polished text auto-pastes |
| `⌘,` | open Settings (same as the tray item) |
| `⌘H` | open History (same as the tray item) |
| `⌘Q` | quit (same as the tray item) |
| `↑` / `↓` in History | page the dictations; eight rows fit the panel |
| `1`–`5` in History | copy a clipboard row again (copy-only: the panel holds the focus) |
| `⌘H` | open History |

Clicking the pill returns focus to it; losing focus hides the pill unless
`MELIORA_WISPR_PIN=1`. The panel never resizes per keystroke and never
bounces.

## 6. Motion

- Panel entrance: opacity 0 → 1 over 180ms (`ease_out_quint`).
- Native window eases between its two heights in 12 steps over 180ms.
- Selection and hover are instant. No spring, no per-keystroke resize.

## 7. Data boundary

`src/core` produces `UiEvent` values over an `EventSink`: session state,
level frames, interim/final turns, shell verbs. The view never calls the
desktop directly. History rows carry text already pasted; the token never
reaches the view.
