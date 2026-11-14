# MelioraWisper — UI spec (Tauri)

The surface as built. The numbers are load-bearing: the native window and the
drawn card have to agree. They live in `ui/pill.css` (the `.card[data-shape]`
rules) and `ui/pill.js` (`REST`, `HOVER`, `LIVE`, `NOTICE`), with the Dock gap in
`src/main.rs` (`GAP_ABOVE_DOCK`) — and in the prose below.

> **Status.** Everything is drawn by the webview now: the pill and its four
> states, the tape, the gestures, the menu-bar item and the popover under it, and
> the Settings/History window (§5) — `ui/settings.html`, fed by
> `settings_snapshot` in `src/settings.rs`.

## 1. Two windows, never one

| | Pill | Settings |
|---|---|---|
| Native window | the card's own size, transparent, borderless | 560 × 620 pt, normal, transparent |
| Card | 68 × 20 rest · 212 × 34 hover · 220 × 44 recording · 244 × 56 notice | 560 × 620, radius 18 |
| Placement | bottom centre, 10pt above the top of the Dock | centred on the primary display |
| Kind | always-on-top, borderless (`redraw` off, mouse passthrough on the margin) | `Normal`, no titlebar, movable |

The pill never grows into a panel. Settings and History are a second window
(`ui/settings.html`), hidden at launch and shown on request; the pill is
unchanged while it is open.

The placement is measured, not assumed. `host::place_at_pointer` asks the system
how much of the display's bottom edge the Dock covers — `NSScreen.visibleFrame`'s
`origin.y` on macOS, the gap between the work area and the screen on Windows —
and puts the frame `GAP_ABOVE_DOCK` above it, on the display the pointer is on. A fixed clearance is wrong
on every Dock but the tallest: the old 128pt guess cleared a magnified Dock and
left the pill floating halfway up the desktop. The gap is not zero because a
card on the Dock's top edge would be drawn **behind the Dock**, which owns a
higher window level — the first build that placed the pill at the very bottom
was invisible in a screenshot while its window reported `alpha = 1`. The pill is
an always-on-top window, so it also stays above the focused app's window.
The measurement is taken when the window opens; moving the Dock while Wisper
runs leaves the pill where it was until the next launch.

The window is the card, so there is no transparent margin that could swallow a
click beside the pill: a click outside the notch reaches the app behind it
because the window is not there. The two sizes are reconciled rather than
tweened together — growing resizes the frame at once and the card animates
inside it, shrinking waits the 200 ms tween so the frame is never wider than
what it draws for longer than the animation — and every resize re-runs the
Dock-aware placement, because the frame is anchored by its bottom edge.

The transparent window means the card draws its own capsule and rim; there is no
window blur to clip, so no native corner masking is needed. Tauri is asked for
`transparent`, `decorations: false`, `shadow: false` and `always_on_top`, and
the host clears the AppKit backdrop and removes the window shadow so a
rounded card does not sit on an opaque rectangle.

## 2. Material and ink

- Card: near-black vertical gradient, `#08080b` at 95% → `#16161d` at 96%,
  with a 1pt rim `rgba(255,255,255,0.08)`. Settings uses a slightly lighter
  pair so the larger surface does not read as a hole.
- Ink `#f1f2f7`, ink-2 `#b7bac4`, ink-3 `#858994`. Mint `#8fe3c6` is live
  state (waveform, ✓, mic presence); red `#ff9a9a` is a refusal or a failure.
- Hover is a white wash (0x1c alpha), never an outline. Press is the same wash
  at 0x2a.
- Font: SF Pro Text on macOS, Segoe UI on Windows — system only. Pill text
  10.5–11pt, settings labels 12.5pt, settings detail 11pt.
- Icons are inline SVG strokes in `ui/index.html`: they scale with the display,
  take their colour from the ink token (`currentColor`), and carry no asset or
  bitmap step. The menu-bar glyph is the exception — a template image is alpha
  only, so it is drawn at runtime in `src/tray.rs`.

## 3. The pill, state by state

| State | Size | Contents |
|---|---|---|
| Rest | 68 × 20 | one mic glyph (ink-2 when the desktop is ready, ink-3 otherwise) |
| Hover | 212 × 34 | the same mic, then **History** and **Settings**, each an icon with its word, unfurling out of it |
| Recording | 220 × 44 | state dot, a scrolling tape of the last second, the interim line's tail, ✓ and ✕ |
| Polishing | 220 × 44 | the same card with the tape gathered into three bouncing dots |
| Notice | 244 × 56 | ✓ in mint / ✕ in red, then the sentence wrapped over up to three lines — a refusal is never cut mid-word |

Hover is the pointer's own position over the frame, polled in Rust
(`spawn_hover_poll`, 33 ms) and sent to the page as `wisper://hover`, rather than
trusted to enter/leave events: this is a non-activating window, and a pointer
that leaves without the window ever becoming key does not always produce a
leave. A shape change resizes the frame under the pointer, which is the other
reason the answer has to come from the cursor and not from the page. Hovering an option tints it and names it; clicking it does the
thing:

- **mic** — start hands-free recording (or finish a live turn). It stays an
  icon: it is the pill's own verb, and the one thing a person already knows.
- **History** — open Settings on the History tab.
- **Settings** — open Settings on the General tab.

The two new options carry their words, because two unlabelled glyphs beside a
microphone asked the reader to guess which was which. The word is laid out at
full width from the first frame and fades in, so the card's expansion is the one
animation; it cannot pop the layout halfway through it.

The pill follows the pointer's **display**. A poll already runs every 33 ms to
decide hover; it now also asks which monitor the cursor is on, and when that is
not the one the pill sits on, it re-applies the card's logical size and re-runs
the Dock-aware placement there. Re-applying the size matters: a display at a
different scale factor otherwise draws the same card larger or smaller. A
pointer that is over the pill is left alone — moving the window then would chase
the cursor opening it. The window also joins every Space and is kept above other
apps, so switching to another window or a full-screen app does not hide it.

The waveform is a tape: 22 rounded columns, one for every 45 ms of the last
second, the newest reading arriving at the right edge and the oldest sliding out
of the left, slid by the fraction of a slice already spent so motion is
continuous. It is fed by this Mac's own microphone. While a turn is live the app meters the samples it is already
capturing — an RMS with a 12 ms attack and a 180 ms release, plus five
log-spaced bands from a filter bank — because a desktop that is not running its
own voice session pushes flat levels, and a waveform has to answer the person
speaking into it. Outside a turn the desktop's `voiceLevel` frames drive the same
tape.

What the row draws is the voice and not the room, because the room is measured
first. The meter keeps the quietest frame of the last 1.5 s as the noise floor
and requires a frame to stand 5 dB above it before it is a voice at all; the
level then maps through an exponential knee (22 dB of range, approached but
never clamped) so a shout cannot flatten the row and a whisper still has room.
A floor cannot be dragged up by the voice it measures: it is the window's
minimum, not a leaky follower, and a window that has not varied by more than
6 dB while the frame sits on its own floor is noise — a fan, a hiss, a hum — and
reads exactly 0. Every band is gated the same way against its own floor before
it joins the shape, so a noisy band cannot light its column.

Each column's colour carries two features. Where the slice sat in the spectrum,
deep teal for the low bands and near-white mint for the bright ones, and its
fundamental: the meter reports the voice's pitch from a normalised
autocorrelation over the last 32 ms (80–400 Hz, parabola-refined, octave-jump
guarded, held across consonants), and intonation tilts the gradient — a low voice
fills from a deeper teal, a rising one brightens towards pale mint. Unvoiced
sound sits in the middle of the tone scale, so a consonant has a colour without
claiming a note.

A column's height is its slice's loudness rounded over its neighbours — 0.25,
0.5, 0.25 — because one column is 55 ms and a consonant lands in a single one:
drawn straight the row is a comb of spikes, rounded it is a shape. Its colour is
where that slice sat in the spectrum, deep teal for the low bands and near-white
mint for the bright ones. Each column is mirrored about the row's middle line and
filled with a vertical gradient, and above and below it sits the contour mark of
the loudest of its slice and the columns beside it: a peak leaves a line floating
over the bars as they fall away from it, and the line travels with the sound
instead of holding a bar in place. The row is dim at its oldest end and
brightest at the live edge, so it reads as flowing in, and it is slid left by the
fraction of a slice already spent, so a reading arrives continuously instead of
every 55 ms.

With nothing to show — the mic still opening, or a silence longer than any comma
— the tape settles into a resting arc that breathes slowly, over 250 ms rather
than in one frame. The dot left of the row is mint while the microphone reports
speech or while the turn is hands-free, grey otherwise.

When the words are handed off to be polished, the mic is closed and there is no
signal left to draw, so the row gives way to three dots that rise and settle out
of step — Wispr Flow's own "working" state, and cheaper to read at 220 × 44 than
a spinning ring. The bars stop where they are and the dots carry the movement, so
the card never looks frozen between speaking and the paste.

While the desktop sends partials, the tail of the interim line sits beside the
tape in ink-2, cut at the front so the newest words are the readable ones. The
tape gives up width only while there are words to show, so the card does not
jump, and a partial is never pasted — the committed line comes from the finished
clip.

## 4. Gestures

| Gesture | Result |
|---|---|
| hold hotkey, release | hold-to-talk: stop, polish, paste into the focused app |
| press, release, press again within 260ms | hands-free: the key is up, the mic stays open |
| press while hands-free | stop, polish, paste |
| ✓ | stop a live turn (the final pastes when it lands) or paste a staged one |
| ✕ | discard: stop the mic and paste nothing |
| menu → Dictate | same as the mic button: start hands-free, or finish |
| menu → History / Settings | open the settings window on that tab |
| menu → Clear history / Quit | empty both histories · exit the app |
| Esc | discard |
| Enter | retry a paste that failed |
| ⌘, / ⌘H / ⌘Q | settings · history · quit |

### The menu-bar menu

A click on the menu-bar item opens a **232 × 186 popover the app draws itself**:
Dictate (with the hotkey beside it), History, Settings…, a rule, Clear history,
Quit MelioraWisper. Esc closes it and every row closes it on the way out.

It is placed under the item from the rect the click event carries. The status
item's own `rect()` reports a zero-height frame on macOS 27, and an `NSMenu`
attached to the item is presented from that frame — above the top of the
screen, invisible. That is why the menu looked dead.

The release closes the microphone at once and pauses the take: a device should
not stay open while a double tap decides, and the audio is already in memory.
The 260 ms window still runs down before the turn ends, and the take is
transcribed during it, so the common single release no longer pays the window
in front of the microphone being freed or the words being asked for. A second
press inside the window reopens the microphone onto the same take and the turn
goes on hands-free, so a double tap still claims the turn instead of losing the
first words. A stop whose transcript never arrives times out with "The desktop
never sent a transcript — try again" rather than recording forever.

## 5. Settings window

A second window: 560 × 620, transparent, borderless, not resizable, hidden until
asked for, centred on the primary display and movable by dragging its header —
the drag is a `drag_settings` command, because Tauri's drag-region attribute
needs a window permission the page is not given. It is `focused` when shown, so
its chords reach the page, and it is a page rather than a native panel: the
snapshot is data, and the window around it is `src/main.rs`.

It opens on the tab it was asked for. Three ways in, one window: the pill's
History option opens it on History, its Settings option on General; the menu's
rows do the same;
`⌘,` and `⌘H` are the pill's own gestures. The tab arrives as
`wisper://settings-tab`.

Two tabs.

- **General** — the shortcut chord and the optional second one, each with
  Change; what ✓/✕ do while recording; how insertion works; the desktop's state
  sentence; Clear history. Footer: the live status, the version, and
  "Everything stays on this Mac".
- **History** — the dictation history (newest first, `time · app — text`, eight
  rows) and the clipboard history (five rows, each with Copy). Clear all empties
  both. Copying puts the row back on the clipboard and sends no keystroke: the
  window has the focus, so there is no app to paste into.

`⌘1` / `⌘2` switch tabs, `⌘W` / Esc hide the window, `⌘Q` quits. Change puts one
chord into capture: the next keystroke with a modifier becomes the spec, Esc
cancels, and a bare key is refused with a sentence rather than silently becoming
Space. The captured chord is written through `core::hotkey::write_spec`, both
chords are registered again from the file, and the snapshot that comes back
carries `registered` — a chord the OS refused is shown in red, never hidden. The
tray tooltip and the pill's hint read the new name through `ShellEvent::
HotkeysChanged`, the same path a launch uses.

The History tab re-reads both files every time it is opened and on every
`wisper://event`, so it can never show a stale count for a paste that just
landed.

## 6. Motion

- Shape changes are one 200ms ease-out tween of both the card's size and how
  far the options are out: CSS transitions on the card
  (`cubic-bezier(0.22, 1, 0.36, 1)`), with the native frame following as
  described in §1. A hover that ends mid-open closes from where it is, never
  from a stale size.
- The options unfurl rather than fade: each button's width grows from 0 inside
  an `overflow_hidden` row, and because the row stays centred the mic does not
  move while they come out.
- Selection and press are instant; only shape changes animate.
- The waveform moves on its own per-frame loop, and that loop only runs while
  there is something to animate: a resting or hovered pill asks for no frames at
  all, so the idle card costs nothing. Two clocks run while listening: the tape
  takes a reading every 45 ms and keeps it, and every column is eased toward its
  new height each frame (spring 0.3) so a 60 Hz sample cannot flicker a bar. The
  row is slid by the fraction of a slice spent, so motion is continuous and a
  slice of travel is exactly one column — writing `0` where the tape already is.
  The dots take over on the same loop while the words are polished. The tape is
  one canvas of 22 rounded bars with a glow on the live edge — no image and no
  per-frame allocation beyond the row the round already has, and the meter itself
  costs five biquads, one envelope and one 32 ms autocorrelation per *sample
  batch*, not per frame.
- Notices clear themselves after 2.5s.

## 7. Data boundary

Wispr captures on this Mac. The first recording raises the OS microphone prompt
for the app; a refused start becomes one pill sentence, and the app does not
poll for permission or ask the desktop to open its microphone. The finished WAV
goes to the desktop's transcribe route for STT and the Brain for polish; the
clip is not kept after the request.

`src/core` produces `UiEvent` values over an `EventSink`: session state,
level frames, interim/final turns, shell verbs. `src/main.rs` is the only
consumer: it performs the OS work (paste, tray, placement), then emits the event
to the page as `wisper://event`. The page never calls the desktop, never sees the
token, and writes every string it receives with `textContent`. Insertion runs in the view because
the keystroke belongs to the focused app, and it first re-activates the app
the turn started in — a click on ✓ moves focus to the pill, and a paste
follows focus. The hand-back is checked, not assumed: the wait for that app to
be frontmost is asked twice and answers honestly, and if it never arrives no
keystroke is sent — the words go to the clipboard and the history and the pill
says "Copied — press ⌘V to paste", because typing a dictation into whichever
window does have the focus is worse than not pasting it.
