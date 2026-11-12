//! MelioraWisper's pill, drawn by the GPU.
//!
//! The pill is a notch, not a panel. At rest it is a 68 × 20 capsule with one
//! mic glyph — closed and quiet, so it reads as a mark rather than a banner.
//! Hovering anywhere in its window opens it to 106 × 34 and reveals the three
//! options (dictate, history, settings), and hovering an option names it.
//! Dictating opens it to 220 × 44 with a live waveform and two round buttons:
//! ✓ commits (paste into the focused field, keep the text on the clipboard),
//! ✕ discards. When the words go off to be polished the tape folds into a
//! loading ring, because the microphone is closed and there is no waveform left
//! to tell the truth with.
//!
//! The native window is one fixed 300 × 64 transparent frame and the card
//! grows inside it, bottom-centred, so nothing resizes a native edge on hover.
//! The frame's transparent margin is not click-opaque: the window ignores mouse
//! events whenever the pointer is off the card, so a click aimed at the app
//! beside the pill lands there. Settings and History live in their own window
//! (`src/ui/settings.rs`); the pill never becomes a panel.
//!
//! The view never calls the desktop and never sees its token. Insertion runs
//! here because the keystroke belongs to the focused app, but only for a
//! committed final plus an explicit gesture — interim text is display only.

pub mod glyph;
pub mod host_window;
pub mod icons;
pub mod menu;
pub mod settings;

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, linear_color_stop, linear_gradient, point, px, rgba, size, AnyElement, AnyWindowHandle,
    Bounds, Context, FocusHandle, IntoElement, KeyDownEvent, Pixels, Render, SharedString, Styled,
    Window, WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
};

use crate::core::clipboard::ClipboardHistory;
use crate::core::dictation::{history_text, DictationManager, TurnPhase};
use crate::core::history::History;
use crate::core::{DictationEvent, EventSink, LevelFrame, SessionState, UiEvent};
use crate::ui::glyph::Glyphs;
use crate::ui::icons::Tint;
use crate::ui::menu::TrayMenu;
use crate::ui::settings::{SettingsApp, Tab};

/// At rest: a closed notch. Hover: the options. Live: waveform plus ✓ and ✕.
///
/// The rest size is deliberately small: a dictate-anywhere pill is on screen
/// whenever the desktop is, so a capsule wide enough to hold three options
/// while they are hidden reads as a bar over the window behind it. The card is
/// a filled capsule at every size, so shrinking it shrinks what is drawn, not
/// just the empty space inside it.
pub const REST: (f32, f32) = (68., 20.);
pub const HOVER: (f32, f32) = (106., 34.);
pub const LIVE: (f32, f32) = (220., 44.);
/// A notice gets three lines: the desktop's refusal sentences are long, and a
/// notch that truncates them mid-word is not an honest status.
pub const NOTICE: (f32, f32) = (244., 56.);

/// How long a shape change takes. Short enough to feel like a response, long
/// enough to read as one movement rather than a jump.
const SHAPE_TWEEN: Duration = Duration::from_millis(200);

/// A shape change in flight: both the card's size and how far the options are
/// out, so one tween keeps them from drifting apart.
#[derive(Clone, Copy)]
struct Tween {
    started: Instant,
    from: (f32, f32),
    to: (f32, f32),
    from_expand: f32,
    to_expand: f32,
}

/// Fast at the start, settling at the end: the pill opens as if it noticed.
fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

/// The frame the window is opened at: the widest card plus a margin. The card
/// shrinks inside it, bottom-centred, so no native edge moves on hover. The
/// margin is transparent and turned click-through, so it cannot swallow a click
/// meant for the app beside the pill.
pub const WINDOW_W: f32 = 300.;
pub const WINDOW_H: f32 = 64.;

/// The gap between the top of the Dock and the bottom of the pill. Small on
/// purpose: the pill belongs on the Dock, and a fixed clearance measured from
/// the display's bottom edge parked it halfway up the desktop instead. It
/// stays a gap rather than an overlap because the Dock owns a higher window
/// level and would draw over the card.
pub const GAP_ABOVE_DOCK: f32 = 10.;

/// What to assume when the host cannot measure the Dock. Erring high keeps the
/// pill visible: a guess that is too small puts it behind the Dock, where it is
/// drawn (alpha 1) and invisible — the failure the first build shipped.
pub const DOCK_FALLBACK: f32 = 96.;

/// The window's top edge on a display whose bottom edge is `display_bottom` in
/// GPUI's top-left screen space, with `dock` points of Dock at the bottom. The
/// card is drawn at the bottom of the fixed frame, so the frame's bottom edge
/// is the card's bottom edge.
pub fn pill_top(display_bottom: Pixels, dock: Pixels) -> Pixels {
    display_bottom - dock - px(GAP_ABOVE_DOCK) - px(WINDOW_H)
}

/// The waveform as a tape: one column for every slice of time, the newest at
/// the right edge and the oldest sliding out of the left. A column is a bar plus
/// the gap after it, so the row travels at a fixed pitch whatever the bars do —
/// which is the one thing a row of level bars cannot do, and the reason a
/// dictation pill usually reads as a bar chart rather than a waveform.
const WAVE_BAR: f32 = 3.;
const WAVE_PITCH: f32 = 4.;
/// How many columns fit, and the one extra that is always emerging past the
/// right edge: the tape is drawn a whole column wider than its window, so a new
/// reading can arrive without leaving a hole at the end of the row.
const WAVE_VISIBLE: usize = 26;
const WAVE_COLUMNS: usize = WAVE_VISIBLE + 1;
const WAVE_VIEW: f32 = WAVE_PITCH * WAVE_VISIBLE as f32;
/// The dot left of the tape that says the microphone is open, and the gap it
/// keeps from the row.
const WAVE_DOT: f32 = 4.;
const WAVE_GAP: f32 = 4.;

/// The column each bar is drawn in. A bar is mirrored about that column's
/// middle line — it grows equally up and down, the way a waveform does — and
/// the space above and below is what a contour mark needs.
const WAVE_COLUMN: f32 = 34.;
/// The shortest bar, and how much height full scale adds to it. The mirroring
/// and the contour marks both read from these, so a tall voice still leaves the
/// column its cap room.
const BAR_MIN: f32 = 3.;
const BAR_SPAN: f32 = 18.;
const CAP_HEIGHT: f32 = 1.5;
const CAP_GAP: f32 = 1.6;
/// How often the tape takes a reading: fast enough that a syllable is a shape
/// rather than a single column, slow enough that the row travels instead of
/// flickering at the frame rate.
const SLICE_SECONDS: f32 = 0.055;
/// How long a silence has to last before the row settles into its resting arc,
/// and how long that settle takes. Longer than the gaps inside a sentence, so a
/// comma never swaps the tape out; short enough to still read as a pause.
const IDLE_AFTER: Duration = Duration::from_millis(700);
const IDLE_SECONDS: f32 = 0.25;

/// The loading ring the tape folds into while the words are being polished: the
/// radius the columns travel to, the dot they shrink to, and how long the fold
/// takes. The ring is the same columns, so nothing is swapped in — the row bends
/// into a circle and starts orbiting.
/// The radius leaves room for the dot on every side: twenty-seven dots on a
/// circle three points apart read as a ring, not as a lumpy bracelet.
const RING_RADIUS: f32 = 14.5;
const RING_DOT: f32 = 2.2;
const RING_DOT_SPAN: f32 = 1.2;
const RING_ALPHA: f32 = 232.0;
const COLLAPSE_SECONDS: f32 = 0.22;
/// How much of the ring's circumference the orbiting light covers: a narrow head
/// with a long tail reads as a spinner rather than a pulse.
const RING_HEAD: f32 = 0.16;
/// The loading light's speed, as a multiple of the arc's own half-hertz phase:
/// 1.6 turns it a little faster than once a second. Quick enough to read as
/// work, slow enough that it never looks impatient.
const RING_SPIN: f32 = 1.6;

const INK: u32 = 0xf1f2f7;
const INK_3: u32 = 0x858994;
const MINT: u32 = 0x8fe3c6;
const MINT_DEEP: u32 = 0x2c6d58;
const MINT_LIGHT: u32 = 0x8fe8cc;
const MINT_PALE: u32 = 0xf2fffa;
const RED: u32 = 0xff9a9a;

/// The card: near-black glass, with a 1pt rim as its only edge.
fn card() -> gpui::Background {
    linear_gradient(
        180.,
        linear_color_stop(rgba(0x08080bf2), 0.),
        linear_color_stop(rgba(0x16161df5), 1.),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Rest,
    Hover,
    Live,
    Notice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Feature {
    Dictate,
    History,
    Settings,
}

impl Feature {
    fn glyph(self) -> &'static str {
        match self {
            Feature::Dictate => "mic",
            Feature::History => "clock",
            Feature::Settings => "sliders",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Feature::Dictate => "wisper-dictate",
            Feature::History => "wisper-history",
            Feature::Settings => "wisper-settings",
        }
    }
}

/// One column of the tape: how loud the microphone was in that slice, where that
/// sound sat in the spectrum, and how high the voice was — kept so the row can be
/// coloured by both.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Slice {
    level: f32,
    band: f32,
    /// The fundamental, mapped to 0 at the bottom of a voice and 1 at the top;
    /// 0.5 is unvoiced, so a consonant has a colour without claiming a pitch.
    pitch: f32,
}

struct Notice {
    text: String,
    bad: bool,
    at: Instant,
}

pub struct Core {
    pub dictation: Arc<DictationManager>,
    pub store: std::path::PathBuf,
}

pub struct WisperApp {
    pub focus: FocusHandle,
    core: Core,
    sink: EventSink,
    glyphs: Glyphs,
    hotkey_label: String,
    /// Both chords, primary first. Settings reads this list rather than a
    /// launch-time label, so a chord changed in Settings is the one it shows.
    hotkeys: Vec<crate::core::hotkey::HotkeyState>,
    status: String,
    status_bad: bool,
    session_ready: bool,
    interim: String,
    polished: String,
    pasted: bool,
    fallback: bool,
    /// True when this turn's words came from the chunk log rather than a
    /// single finished-file transcription. The pill says so honestly.
    chunked: bool,
    last_app: String,
    levels: [f32; 5],
    rms: f32,
    /// The voice's fundamental in Hz from the last frame, 0 when unvoiced.
    pitch: f32,
    is_speaking: bool,
    /// The tape: the last second of readings, oldest first. The last entry is
    /// the live edge, eased toward the meter every frame until its slice is
    /// pushed in behind it.
    tape: [Slice; WAVE_COLUMNS],
    /// How far into the current slice the row has travelled, in seconds, so the
    /// tape glides between readings instead of stepping by a whole column.
    slice: f32,
    /// When the row last advanced, and the phase its idle motion runs on.
    bars_at: Option<Instant>,
    pulse: f32,
    /// 0 while the tape is live, 1 when the row is the resting arc. Eased, so a
    /// silence settles into the arc instead of swapping one waveform for another.
    idle: f32,
    /// 0 while the row is a row, 1 when it has folded into the loading ring.
    /// Eased on its own clock, so the fold is one movement out of the arc.
    collapse: f32,
    /// When a meter frame with audio behind it last arrived. A live turn's
    /// meter is the only source it has, and a pause in the words is the absence
    /// of those frames rather than a flat one from somewhere else.
    heard_at: Option<Instant>,
    hands_free: bool,
    hovering: bool,
    watching: bool,
    click_through: bool,
    /// The card's size right now: tweened between shapes, never snapped.
    card: (f32, f32),
    /// 0 at rest, 1 with the options out. The icons unfurl with it.
    expand: f32,
    tween: Option<Tween>,

    hover_icon: Option<Feature>,
    notice: Option<Notice>,
    settings: Option<AnyWindowHandle>,
    menu: Option<AnyWindowHandle>,
}

impl WisperApp {
    pub fn new(
        core: Core,
        sink: EventSink,
        hotkeys: Vec<crate::core::hotkey::HotkeyState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let hotkey_label = hotkeys
            .first()
            .map(|state| state.label.clone())
            .unwrap_or_default();
        Self {
            focus: cx.focus_handle(),
            core,
            sink,
            glyphs: Glyphs::new(),
            hotkey_label,
            hotkeys,
            status: "Waiting for Meliora…".to_string(),
            status_bad: false,
            session_ready: false,
            interim: String::new(),
            polished: String::new(),
            pasted: false,
            fallback: false,
            chunked: false,
            last_app: String::new(),
            levels: [0.0; 5],
            rms: 0.0,
            pitch: 0.0,
            is_speaking: false,
            tape: resting_tape(),
            slice: 0.0,
            bars_at: None,
            pulse: 0.0,
            idle: 1.0,
            collapse: 0.0,
            heard_at: None,
            hands_free: false,
            hovering: false,
            watching: false,
            click_through: false,
            card: REST,
            expand: 0.,
            tween: None,
            hover_icon: None,
            notice: None,
            settings: None,
            menu: None,
        }
    }

    /// Settings saved a chord: take the chords the host actually registered,
    /// so the menu's shortcut row cannot keep naming the old one.
    pub fn set_hotkeys(
        &mut self,
        hotkeys: Vec<crate::core::hotkey::HotkeyState>,
        cx: &mut Context<Self>,
    ) {
        self.hotkey_label = hotkeys
            .first()
            .map(|state| state.label.clone())
            .unwrap_or_default();
        self.hotkeys = hotkeys;
        cx.notify();
    }

    fn hover(&mut self, inside: bool, cx: &mut Context<Self>) {
        if self.hovering == inside {
            return;
        }
        self.hovering = inside;
        if !inside {
            self.hover_icon = None;
        }
        cx.notify();
    }

    /// Moves the card toward a shape, one eased step per frame.
    ///
    /// A new target replaces the tween from wherever the card is at that
    /// moment, so a hover that ends mid-open closes from the middle instead of
    /// snapping back to a stale size first.
    fn advance(&mut self, target: (f32, f32), to_expand: f32, window: &mut Window) {
        if self.tween.map(|tween| (tween.to, tween.to_expand)) != Some((target, to_expand)) {
            if self.card != target || self.expand != to_expand {
                self.tween = Some(Tween {
                    started: Instant::now(),
                    from: self.card,
                    to: target,
                    from_expand: self.expand,
                    to_expand,
                });
            } else {
                self.tween = None;
            }
        }
        let Some(tween) = self.tween else {
            return;
        };
        let elapsed = tween.started.elapsed().as_secs_f32() / SHAPE_TWEEN.as_secs_f32();
        let eased = ease_out(elapsed.clamp(0., 1.));
        self.card = (
            tween.from.0 + (tween.to.0 - tween.from.0) * eased,
            tween.from.1 + (tween.to.1 - tween.from.1) * eased,
        );
        self.expand = tween.from_expand + (tween.to_expand - tween.from_expand) * eased;
        if elapsed >= 1. {
            self.card = tween.to;
            self.expand = tween.to_expand;
            self.tween = None;
        } else {
            window.request_animation_frame();
        }
    }

    fn card_size(&self) -> (f32, f32) {
        match self.shape() {
            Shape::Rest => REST,
            Shape::Hover => HOVER,
            Shape::Live => LIVE,
            Shape::Notice => NOTICE,
        }
    }

    fn shape(&self) -> Shape {
        match self.core.dictation.phase() {
            TurnPhase::Listening | TurnPhase::Polishing => Shape::Live,
            _ if self.notice.is_some() => Shape::Notice,
            _ if self.hovering => Shape::Hover,
            _ => Shape::Rest,
        }
    }

    /// Hotkey down: hold to talk, or upgrade a turn to hands-free.
    pub fn press(&mut self, cx: &mut Context<Self>) {
        self.record_target();
        self.core.dictation.press();
        cx.notify();
    }

    /// Hotkey up: the manager defers the stop just long enough to catch a
    /// double press.
    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.core.dictation.release();
        cx.notify();
    }

    /// Tray "Dictate" or a click on the mic glyph.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.record_target();
        self.core.dictation.toggle();
        cx.notify();
    }

    /// The frontmost app, recorded when a turn starts. Without it a click on
    /// the pill would name Wisper itself as the paste target.
    ///
    /// This reads AppKit on the main thread — microseconds — instead of
    /// spawning `osascript` on a worker (213 ms, and still running when a very
    /// short turn ended, which left the paste target unnamed).
    fn record_target(&self) {
        crate::host::refresh_frontmost();
        self.core.dictation.set_target(crate::host::frontmost_app());
    }

    fn commit(&mut self, cx: &mut Context<Self>) {
        match self.core.dictation.phase() {
            TurnPhase::Listening => self.core.dictation.finish(),
            TurnPhase::Polishing => {}
            _ => self.paste_current(cx),
        }
        cx.notify();
    }

    fn discard(&mut self, cx: &mut Context<Self>) {
        match self.core.dictation.phase() {
            TurnPhase::Listening | TurnPhase::Polishing => self.core.dictation.cancel(),
            _ => {
                self.polished.clear();
                self.set_notice("Nothing to discard", false, cx);
            }
        }
        cx.notify();
    }

    fn activate_feature(&mut self, feature: Feature, cx: &mut Context<Self>) {
        match feature {
            Feature::Dictate => self.toggle(cx),
            Feature::History => self.open_settings(Tab::History, cx),
            Feature::Settings => self.open_settings(Tab::General, cx),
        }
    }

    /// Settings and History belong to their own window — opening them must
    /// never turn the pill into a panel.
    pub fn open_settings(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if let Some(handle) = self.settings {
            if handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
        }
        let bounds = {
            let display = cx.primary_display();
            let (x, y) = display
                .map(|display| {
                    let bounds = display.bounds();
                    (
                        bounds.origin.x + bounds.size.width / 2.0 - px(settings::WIDTH / 2.0),
                        bounds.origin.y + bounds.size.height / 2.0 - px(settings::HEIGHT / 2.0),
                    )
                })
                .unwrap_or((px(240.), px(120.)));
            Bounds::new(point(x, y), size(px(settings::WIDTH), px(settings::HEIGHT)))
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            // A non-activating panel accepts clicks while the agent is not the
            // frontmost app. A `Normal` window of an unbundled process never
            // becomes key, so it painted and then ignored every click.
            kind: WindowKind::PopUp,
            // The person asked for a window they can move and grow; a
            // fixed-size window reads as a bug even when the scroll container
            // is doing the honest work.
            is_resizable: true,
            is_minimizable: false,
            is_movable: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let store = self.core.store.clone();
        let hotkeys = self.hotkeys.clone();
        let status = self.status.clone();
        let status_bad = self.status_bad;
        let sink = self.sink.clone();
        let opened = cx.open_window(options, move |window, cx| {
            let view =
                cx.new(|cx| SettingsApp::new(store, hotkeys, status, status_bad, tab, sink, cx));
            window.focus(&view.read(cx).focus);
            view
        });
        if let Ok(handle) = opened {
            // Opening a panel is a summon too: it belongs on the screen the
            // pointer is on, not on the display the process started from.
            let _ = handle.update(cx, |_, window, _| {
                crate::ui::host_window::place(
                    window,
                    settings::WIDTH,
                    settings::HEIGHT,
                    crate::host::Placement::Centred,
                )
            });
            self.settings = Some(handle.into());
            crate::host::remove_window_shadow();
            // Accessory app: the new window is not key until the app is
            // active, so without this it draws and then ignores every click.
            crate::host::activate();
            if let Some(handle) = self.settings {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
        } else if let Err(error) = opened {
            eprintln!("meliora-wisper: the settings window could not open: {error}");
        }
    }

    /// The menu-bar item's menu, as a popover we place ourselves. AppKit puts
    /// an `NSMenu` attached to a status item where that item's frame says, and
    /// here the frame reports zero height: the menu opened off the top of the
    /// screen, invisible, so a click on the icon seemed to do nothing.
    pub fn open_menu(&mut self, anchor_x: i32, anchor_y: i32, cx: &mut Context<Self>) {
        if let Some(handle) = self.menu {
            if handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
            {
                self.menu = None;
                return;
            }
        }
        let bounds = {
            let display = cx.primary_display();
            let (x, y) = display
                .map(|display| {
                    let bounds = display.bounds();
                    let right = bounds.origin.x + bounds.size.width - px(8.);
                    let left = (px(anchor_x as f32) + px(8.) - px(menu::WIDTH)).min(right);
                    (
                        left.max(bounds.origin.x + px(8.)),
                        bounds.origin.y + px(anchor_y as f32) + px(6.),
                    )
                })
                .unwrap_or((px(1200.), px(38.)));
            Bounds::new(point(x, y), size(px(menu::WIDTH), px(menu::HEIGHT)))
        };
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let hotkey = self.hotkey_label.clone();
        let sink = self.sink.clone();
        let opened = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| TrayMenu::new(hotkey, sink, cx));
            window.focus(&view.read(cx).focus);
            view
        });
        match opened {
            Ok(handle) => {
                self.menu = Some(handle.into());
                crate::host::activate();
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            Err(error) => {
                eprintln!("meliora-wisper: the menu window could not open: {error}");
            }
        }
    }

    pub fn clear_history(&mut self, cx: &mut Context<Self>) {
        let mut history = History::new(&self.core.store);
        history.clear();
        let mut clips = ClipboardHistory::new(&self.core.store);
        clips.clear();
        self.set_notice("History cleared", false, cx);
    }

    /// Paste the staged polish into the focused app, on a worker thread so the
    /// clipboard dance and the paste keystroke never hitch a GPU frame. Only a
    /// committed final pastes; interim text is display only, always. A turn
    /// pastes once: after `Pasted`, ✓ is a no-op, not a duplicate.
    fn paste_current(&mut self, cx: &mut Context<Self>) {
        if self.polished.trim().is_empty() {
            self.set_notice("Nothing staged yet — dictate first", true, cx);
            return;
        }
        if self.pasted {
            return;
        }
        self.pasted = true;
        let text = self.polished.clone();
        let interim = self.interim.clone();
        let app = self.last_app.clone();
        let store = self.core.store.clone();
        let sink = self.sink.clone();
        let dictation = self.core.dictation.clone();
        std::thread::spawn(move || {
            let focusing = Instant::now();
            // A click on ✓ moved focus to the pill; give the target its focus
            // back before the keystroke, or the paste lands in our own window.
            // Activation is async underneath the OS answer, so wait for the
            // target to actually be frontmost — and believe the answer. A
            // target that never arrives gets no keystroke: typing the dictation
            // into whichever window does have the focus is worse than leaving it
            // on the clipboard for the person to paste.
            let delivered = crate::host::bring_forward(&app, 700);
            let focus = focusing.elapsed();
            std::thread::sleep(Duration::from_millis(90));
            let inserting = Instant::now();
            // The insert runs on this worker, and a panic there must surface
            // as the turn's Failed event rather than take the process down: an
            // aborting thread takes the whole app with it. The dictation is on
            // the clipboard either way, so nothing the person said is lost.
            let inserted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::host::insert_text(&text, delivered)
            }));
            let insert = inserting.elapsed();
            eprintln!(
                "meliora-wisper: turn paste: focus {focus:?}, insert {insert:?}, delivered \
                 {delivered}, {} since the stop request",
                dictation
                    .since_stop_requested()
                    .map(|elapsed| format!("{} ms", elapsed.as_millis()))
                    .unwrap_or_else(|| "an unmeasured time".to_string())
            );
            eprintln!("meliora-wisper: the paste step answered: {inserted:?}");
            let displaced = match inserted {
                Ok(Ok(displaced)) => displaced,
                Ok(Err(message)) => {
                    sink(UiEvent::Dictation(DictationEvent::Failed { message }));
                    return;
                }
                Err(payload) => {
                    let reason = payload
                        .downcast_ref::<String>()
                        .map(|value| value.clone())
                        .or_else(|| {
                            payload
                                .downcast_ref::<&str>()
                                .map(|value| (*value).to_string())
                        })
                        .unwrap_or_else(|| "the paste step panicked".to_string());
                    sink(UiEvent::Dictation(DictationEvent::Failed {
                        message: format!("Wisper could not paste: {reason}"),
                    }));
                    return;
                }
            };
            let mut history = History::new(&store);
            history.push(history_text(&interim, &text), app);
            ClipboardHistory::record(&store, displaced, &text);
            if delivered {
                sink(UiEvent::Dictation(DictationEvent::Pasted { text }));
            } else {
                // The words are on the clipboard and in the history, so the turn
                // is not lost — but the paste did not go where it was meant to,
                // and the pill says so instead of claiming "Pasted ✓".
                sink(UiEvent::Dictation(DictationEvent::Failed {
                    message: "Copied — the app did not come forward. Press ⌘V to paste."
                        .to_string(),
                }));
            }
        });
        cx.notify();
    }

    fn set_notice(&mut self, text: impl Into<String>, bad: bool, cx: &mut Context<Self>) {
        self.notice = Some(Notice {
            text: text.into(),
            bad,
            at: Instant::now(),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2600))
                .await;
            let _ = this.update(cx, |this, cx| {
                let stale = this
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.at.elapsed() >= Duration::from_millis(2500));
                if stale {
                    this.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.platform {
            match event.keystroke.key.as_str() {
                "," => self.open_settings(Tab::General, cx),
                "h" => self.open_settings(Tab::History, cx),
                "q" => (self.sink)(UiEvent::Shell(crate::core::ShellEvent::Quit)),
                _ => {}
            }
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.discard(cx),
            "enter" => self.commit(cx),
            _ => {}
        }
    }

    pub fn on_event(&mut self, event: UiEvent, cx: &mut Context<Self>) {
        match event {
            UiEvent::Session(state) => match state {
                SessionState::Waiting => {
                    self.session_ready = false;
                    self.status = "Waiting for Meliora…".to_string();
                    self.status_bad = false;
                }
                SessionState::Ready { .. } => {
                    self.session_ready = true;
                    self.status = "Ready".to_string();
                    self.status_bad = false;
                }
                SessionState::HealthOnly { error, reason } => {
                    self.session_ready = false;
                    self.status = if error.is_empty() {
                        format!("Dictation closed ({reason})")
                    } else {
                        error
                    };
                    self.status_bad = true;
                }
                SessionState::Refused { message, .. } => {
                    self.session_ready = false;
                    self.status = message;
                    self.status_bad = true;
                }
            },
            UiEvent::Levels(frame) => {
                // While a turn owns the microphone, the meter is that turn's own
                // capture: the desktop is not running a voice session then, and
                // the levels it pushes are flat. This guard used to drop *every*
                // frame in this phase — the turn's own frames among them — so a
                // dictation never moved the waveform at all, which is a waveform
                // that does not answer a microphone. Only the empty frames are
                // dropped now, and the turn's own pauses are timed by
                // `advance_wave`, which already owns the animation clock.
                let listening = self.core.dictation.phase() == TurnPhase::Listening;
                let empty = frame.rms <= 0.001 && frame.bands.iter().all(|band| *band <= 0.001);
                if listening && empty {
                    return;
                }
                if !empty {
                    self.heard_at = Some(Instant::now());
                }
                let LevelFrame {
                    rms,
                    bands,
                    is_speaking,
                    pitch,
                } = frame;
                self.levels = bands;
                self.rms = rms;
                self.is_speaking = is_speaking;
                self.pitch = pitch;
            }
            UiEvent::Interim(text) => {
                self.interim = text;
            }
            UiEvent::Dictation(DictationEvent::Listening) => {
                self.interim.clear();
                self.polished.clear();
                self.pasted = false;
                self.notice = None;
                // A new turn starts with no history: a tape left over from the
                // last dictation would claim a second of audio this one has not
                // heard yet.
                self.tape = resting_tape();
                self.slice = 0.0;
                self.idle = 1.0;
                self.collapse = 0.0;
                self.pitch = 0.0;
            }
            UiEvent::Dictation(DictationEvent::HandsFree { on }) => {
                self.hands_free = on;
            }
            UiEvent::Dictation(DictationEvent::Polishing { raw }) => {
                self.interim = raw;
            }
            UiEvent::Dictation(DictationEvent::Ready {
                raw,
                polished,
                app,
                fallback,
                chunked,
            }) => {
                self.interim = raw;
                self.polished = polished;
                self.last_app = app;
                self.pasted = false;
                self.fallback = fallback;
                self.chunked = chunked;
                // Release (or ✓) was the gesture: the polished text goes into
                // the focused app on its own. Enter only retries a failure.
                self.paste_current(cx);
                return;
            }
            UiEvent::Dictation(DictationEvent::Pasted { text }) => {
                self.polished = text;
                self.last_app.clear();
                self.hands_free = false;
                let mark = if self.chunked {
                    // The turn's words came from the chunk log: the finished-file
                    // answer timed out, so the honest surface is that they were
                    // processed in chunks, not pasted from a single pass.
                    "Dictation Processed"
                } else if self.fallback {
                    "Pasted — basic cleanup (Brain unreachable)"
                } else {
                    "Pasted ✓"
                };
                self.set_notice(mark, false, cx);
                return;
            }
            UiEvent::Dictation(DictationEvent::Copied { text }) => {
                self.set_notice(format!("Copied “{}”", short(&text)), false, cx);
                return;
            }
            UiEvent::Dictation(DictationEvent::Cancelled) => {
                self.polished.clear();
                self.hands_free = false;
                self.set_notice("Discarded", false, cx);
                return;
            }
            UiEvent::Dictation(DictationEvent::Failed { message }) => {
                self.status = message.clone();
                self.status_bad = true;
                self.pasted = false;
                self.set_notice(message, true, cx);
                return;
            }
            UiEvent::Shell(_) => {}
        }
        cx.notify();
    }

    // ---------- drawing ----------------------------------------------------

    /// The closed pill and its open state, drawn by the same row: at rest only
    /// the mic is out, and the options grow sideways out of it. Because the row
    /// stays centred, the mic does not move while they unfurl.
    fn hover_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let expand = self.expand.clamp(0., 1.);
        div()
            .w_full()
            .h_full()
            .px(px(6. * expand))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(2. * expand))
            .child(self.feature_button(
                Feature::Dictate,
                1.,
                if self.session_ready {
                    Tint::Ink2
                } else {
                    Tint::Ink3
                },
                cx,
            ))
            .child(self.feature_button(Feature::History, expand, Tint::Ink2, cx))
            .child(self.feature_button(Feature::Settings, expand, Tint::Ink2, cx))
            .into_any_element()
    }

    fn notice_card(&self) -> AnyElement {
        let Some(notice) = &self.notice else {
            return div().into_any_element();
        };
        div()
            .w_full()
            .h_full()
            .px(px(14.))
            .py(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(self.glyphs.img(
                if notice.bad { "x" } else { "check" },
                if notice.bad { Tint::Red } else { Tint::Mint },
                12.,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(11.))
                    .text_color(gpui::rgb(if notice.bad { RED } else { INK }))
                    .child(SharedString::from(notice.text.clone())),
            )
            .into_any_element()
    }

    fn live_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let polishing = self.core.dictation.phase() == TurnPhase::Polishing;
        div()
            .w_full()
            .h_full()
            .px(px(12.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(self.waveform(polishing))
            .child(div().flex_1())
            .child(self.round_button("check", Tint::Mint, 0x8fe3c62e, true, cx))
            .child(self.round_button("x", Tint::Ink, 0xffffff26, false, cx))
            .into_any_element()
    }

    /// Advance the waveform's own motion by one frame.
    ///
    /// Two clocks run here. The tape takes a reading every SLICE_SECONDS and
    /// keeps it, and the live edge is eased toward the meter every frame so a
    /// 60 Hz sample does not flicker a three-point bar. The idle factor eases
    /// toward 1 whenever the microphone has been quiet long enough, which is
    /// what turns history back into the resting arc without a jump.
    fn advance_wave(&mut self) {
        let now = Instant::now();
        let elapsed = self
            .bars_at
            .map(|last| now.saturating_duration_since(last).as_secs_f32())
            .unwrap_or(0.0)
            .clamp(0.0, 0.1);
        self.bars_at = Some(now);
        self.pulse = (self.pulse + elapsed * std::f32::consts::TAU * 0.5) % std::f32::consts::TAU;

        let listening = self.core.dictation.phase() == TurnPhase::Listening;
        // A live turn's meter is its own capture, so the gaps between words are
        // the absence of frames rather than a flat one. A pause inside a
        // sentence must not swap the tape out, so the idle clock waits longer
        // than any comma.
        let silent = if listening {
            !self.heard_at.is_some_and(|at| at.elapsed() < IDLE_AFTER)
        } else {
            true
        };
        let step = 1.0 - (-elapsed / IDLE_SECONDS).exp();
        self.idle += (if silent { 1.0 } else { 0.0 } - self.idle) * step;

        // Polishing closes the microphone, so the row has nothing left to say
        // about the room: it folds into the ring and the ring does the talking.
        // The fold runs on its own clock so it starts from the arc it settled
        // into, not from a jump.
        let working = self.core.dictation.phase() == TurnPhase::Polishing;
        let fold = 1.0 - (-elapsed / COLLAPSE_SECONDS).exp();
        self.collapse += (if working { 1.0 } else { 0.0 } - self.collapse) * fold;

        // The newest column is the microphone now, eased just enough that the
        // edge reads as a level rather than as noise.
        let reading = reading(&self.levels, self.rms, self.pitch);
        let live = {
            let edge = self.tape.last_mut().expect("the tape is never empty");
            let step = 1.0 - (-elapsed / 0.045).exp();
            edge.level = (edge.level + (reading.level - edge.level) * step).clamp(0.0, 1.0);
            edge.band = (edge.band + (reading.band - edge.band) * step).clamp(0.0, 1.0);
            *edge
        };
        // A stall on the main thread — a display crossing, a slow frame — must
        // not push a burst of identical readings that then all scroll past.
        self.slice = (self.slice + elapsed).min(SLICE_SECONDS * 3.0);
        while self.slice >= SLICE_SECONDS {
            self.slice -= SLICE_SECONDS;
            push_slice(&mut self.tape, live);
        }
    }

    /// The live row: a tape of the last second of speech, or the resting arc it
    /// settles into when the microphone has nothing to say.
    ///
    /// The bars come from the tape rather than from the last meter frame, so the
    /// row moves because time passes and not because a sample arrived: a held
    /// vowel travels left under the contour of its own peak instead of standing
    /// still, which is the difference between a meter and a waveform. The arc is
    /// blended over the tape by `idle`, so a silence settles instead of swapping
    /// one waveform for another; while the desktop is working on the words a
    /// light runs through the arc, because the mic is closed then and the arc is
    /// the only truthful motion it has.
    fn waveform(&self, polishing: bool) -> AnyElement {
        // One resolved row, drawn two ways: as the tape, or — once the words are
        // being polished — as the same columns folded into a ring.
        let resolved = wave_columns(&self.tape, self.idle, self.pulse, polishing);
        let rest = if polishing {
            1.0
        } else {
            self.idle.clamp(0.0, 1.0)
        };
        let row: AnyElement = if self.collapse > 0.001 {
            div()
                .relative()
                .w(px(WAVE_VIEW))
                .h(px(WAVE_COLUMN))
                .overflow_hidden()
                .children(
                    folded_columns(&resolved, self.pulse, self.collapse)
                        .into_iter()
                        .map(folded_element),
                )
                .into_any_element()
        } else {
            let columns: Vec<AnyElement> = resolved.into_iter().map(column_element).collect();
            let offset = scroll_offset(self.slice, rest);
            div()
                .relative()
                .w(px(WAVE_VIEW))
                .h(px(WAVE_COLUMN))
                .overflow_hidden()
                // The row is a column wider than its window and is slid left
                // by the fraction of the slice already spent, so a reading
                // arrives continuously instead of every 55 ms.
                .child(
                    div()
                        .absolute()
                        .left(px(-offset))
                        .top(px(0.))
                        .flex()
                        .items_center()
                        .gap(px(WAVE_PITCH - WAVE_BAR))
                        .children(columns),
                )
                .into_any_element()
        };
        let speaking = self.is_speaking || self.hands_free;
        div()
            .flex()
            .items_center()
            .gap(px(WAVE_GAP))
            .child(
                div()
                    .w(px(WAVE_DOT))
                    .h(px(WAVE_DOT))
                    .rounded_full()
                    .bg(rgba(
                        (if speaking { MINT } else { INK_3 } << 8)
                            | if speaking { 0xf2 } else { 0xb0 },
                    )),
            )
            .child(row)
            .into_any_element()
    }

    fn round_button(
        &self,
        glyph: &'static str,
        tint: Tint,
        background: u32,
        commit: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(if commit {
                "wisper-commit"
            } else {
                "wisper-discard"
            })
            .w(px(24.))
            .h(px(24.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(background))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(0xffffff2a)))
            .child(self.glyphs.img(glyph, tint, 11.))
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, cx| {
                if commit {
                    this.commit(cx);
                } else {
                    this.discard(cx);
                }
            }))
            .into_any_element()
    }

    fn feature_button(
        &self,
        feature: Feature,
        reveal: f32,
        idle_tint: Tint,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.hover_icon == Some(feature);
        let reveal = reveal.clamp(0., 1.);
        div()
            .id(feature.id())
            .w(px(26. * reveal))
            .h_full()
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .cursor_pointer()
            .when(active, |el| el.bg(rgba(0xffffff1c)))
            .child(self.glyphs.img(
                feature.glyph(),
                if active { Tint::Ink } else { idle_tint },
                12.,
            ))
            .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                if *hovered {
                    this.hover_icon = Some(feature);
                } else if this.hover_icon == Some(feature) {
                    this.hover_icon = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, cx| {
                this.activate_feature(feature, cx);
            }))
            .into_any_element()
    }
}

/// A bar's drawn height, and its top and bottom edges inside the column.
///
/// Mirrored about the middle line: the bar grows equally up and down from it,
/// which is what makes the row read as a waveform rather than a bar chart.
fn bar_edges(level: f32) -> (f32, f32, f32) {
    let height = BAR_MIN + BAR_SPAN * level.clamp(0.0, 1.0);
    let top = (WAVE_COLUMN - height) / 2.0;
    (height, top, top + height)
}

/// The top edge of a peak cap: a short mark at the peak's distance from the
/// middle line, held clear of the bar itself.
fn cap_top(peak: f32, above: bool) -> f32 {
    let (_, top, bottom) = bar_edges(peak);
    if above {
        top - CAP_GAP - CAP_HEIGHT
    } else {
        bottom + CAP_GAP
    }
}

/// Where in the spectrum a frame sits: 0 at the deepest band, 1 at the
/// brightest, weighted by how much each band carries. This is the colour of the
/// row — a vowel glows from the middle of the spectrum, a consonant flashes pale
/// at the top of it — without drawing a second row of anything.
fn centroid(levels: &[f32; 5]) -> f32 {
    let total: f32 = levels.iter().map(|level| level.clamp(0.0, 1.0)).sum();
    if total <= 0.0005 {
        return 0.35;
    }
    let weighted: f32 = levels
        .iter()
        .enumerate()
        .map(|(index, level)| index as f32 * level.clamp(0.0, 1.0))
        .sum();
    (weighted / total / (levels.len() - 1) as f32).clamp(0.0, 1.0)
}

/// The tape's newest column from one meter frame: how loud, and in what colour.
///
/// Loudness is the strongest band rather than the mean, so a word that lives in
/// one band still moves the row; the power curve lifts a quiet voice into view
/// without inventing level for silence, which is what the resting arc is for.
fn reading(levels: &[f32; 5], rms: f32, pitch: f32) -> Slice {
    let strongest = levels.iter().copied().fold(0.0, f32::max).clamp(0.0, 1.0);
    let presence = 0.65 + 0.35 * rms.clamp(0.0, 1.0);
    Slice {
        level: (strongest.powf(0.8) * presence).clamp(0.0, 1.0),
        band: centroid(levels),
        pitch: tone_of(pitch),
    }
}

/// Where a fundamental sits on the row's 0–1 tone scale.
///
/// Log-spaced over 80–400 Hz, because pitch is heard in octaves and not in
/// hertz: an octave up is the same distance everywhere on the row. No pitch is
/// 0.5, the middle of the scale, so an unvoiced consonant has a colour without
/// claiming a note.
fn tone_of(pitch_hz: f32) -> f32 {
    if pitch_hz <= 0.0 {
        return 0.5;
    }
    const LOW_HZ: f32 = 80.0;
    const HIGH_HZ: f32 = 400.0;
    ((pitch_hz / LOW_HZ).log2() / (HIGH_HZ / LOW_HZ).log2()).clamp(0.0, 1.0)
}

/// The row with no audio behind it: a smooth arc, tallest in the middle.
fn arc_at(position: f32) -> f32 {
    // sin(pi) is a hair below zero, and a negative base under a fractional
    // power is NaN — which is one bar of nothing at the end of the row.
    let wave = (std::f32::consts::PI * position.clamp(0.0, 1.0))
        .sin()
        .clamp(0.0, 1.0);
    0.12 + 0.88 * wave.powf(1.3)
}

/// How much lift a column of the arc gets: its slow breath, and — while the
/// desktop is working on the words — a light running from one end of the row to
/// the other. One travelling light says more about work in progress than the
/// whole row swelling together, and it costs nothing but a phase.
fn arc_lift(position: f32, phase: f32, working: bool) -> f32 {
    let breath = 1.0 + 0.07 * phase.sin();
    if !working {
        return breath;
    }
    let travel = (phase / std::f32::consts::TAU * 1.6 - 0.3).clamp(0.0, 1.0);
    let head = (-((position - travel) / 0.16).powi(2)).exp();
    breath * (0.5 + 0.8 * head)
}

/// How far the tape has slid left inside its window, in points. A whole slice of
/// travel is exactly one pitch, so the reset to zero lands on the column just
/// pushed and the row never jumps; the resting arc does not scroll at all,
/// because it is not a tape.
fn scroll_offset(slice: f32, rest: f32) -> f32 {
    WAVE_PITCH * (slice / SLICE_SECONDS).clamp(0.0, 1.0) * (1.0 - rest.clamp(0.0, 1.0))
}

/// One reading in, one column out: the whole tape moves left and the newest
/// reading opens at the right edge.
fn push_slice(tape: &mut [Slice], live: Slice) {
    if tape.is_empty() {
        return;
    }
    tape.rotate_left(1);
    let last = tape.len() - 1;
    tape[last] = live;
}

/// One column's loudness, rounded over its neighbours: 0.25, 0.5, 0.25.
fn tape_level(tape: &[Slice; WAVE_COLUMNS], index: usize) -> f32 {
    let at = |step: isize| {
        let index = step.clamp(0, WAVE_COLUMNS as isize - 1) as usize;
        tape[index].level
    };
    let index = index as isize;
    (0.25 * at(index - 1) + 0.5 * at(index) + 0.25 * at(index + 1)).clamp(0.0, 1.0)
}

/// The loudness contour: each column's mark is the loudest of itself and the
/// columns either side, so a peak leaves a line floating above the bars as they
/// fall away from it — and the line travels with the sound rather than holding a
/// bar in place for the rest of the turn.
fn contour_of(tape: &[Slice; WAVE_COLUMNS]) -> [f32; WAVE_COLUMNS] {
    std::array::from_fn(|index| {
        let from = index.saturating_sub(1);
        let to = (index + 1).min(WAVE_COLUMNS - 1);
        tape[from..=to]
            .iter()
            .map(|slice| slice.level)
            .fold(0.0, f32::max)
    })
}

/// A colour between two others, per channel.
fn mix(from: u32, to: u32, amount: f32) -> u32 {
    let amount = amount.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let a = ((from >> shift) & 0xff) as f32;
        let b = ((to >> shift) & 0xff) as f32;
        ((a + (b - a) * amount).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// A tape with nothing on it yet: the arc, so the first frame of a dictation is
/// the row at rest rather than a row of dots.
fn resting_tape() -> [Slice; WAVE_COLUMNS] {
    std::array::from_fn(|index| Slice {
        level: arc_at(index as f32 / (WAVE_COLUMNS - 1) as f32),
        band: 0.5,
        pitch: 0.5,
    })
}

/// One column of the row, resolved from the tape: everything the paint needs and
/// nothing the state has, so the shape can be tested — and driven — without a
/// window. A row that paints outside its column is a bug no window will report.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Column {
    top: f32,
    height: f32,
    /// The bar's gradient, bright end and deep end, and its alpha.
    lit: u32,
    deep: u32,
    alpha: u32,
    /// The contour marks above and below it, when its slice ran louder than the
    /// bar: where they sit, and how bright they are.
    cap: Option<Caps>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Caps {
    above: f32,
    below: f32,
    alpha: u32,
}

/// The whole row for one frame: the tape blended into the resting arc by `idle`,
/// under its own contour, dimmed at both ends of the window.
///
/// The bars come from the tape rather than from the last meter frame, so the row
/// moves because time passes and not because a sample arrived: a held vowel
/// travels left under the contour of its own peak instead of standing still,
/// which is the difference between a meter and a waveform. Dimming the ends is
/// what makes the row read as travelling through the pill rather than stopping
/// at its edge — a new reading fades up as it moves in from the right.
fn wave_columns(
    tape: &[Slice; WAVE_COLUMNS],
    idle: f32,
    pulse: f32,
    polishing: bool,
) -> Vec<Column> {
    let rest = if polishing { 1.0 } else { idle.clamp(0.0, 1.0) };
    let contour = contour_of(tape);
    (0..WAVE_COLUMNS)
        .map(|index| {
            let position = index as f32 / (WAVE_COLUMNS - 1) as f32;
            let cell = tape[index];
            let arc = arc_at(position) * arc_lift(position, pulse, polishing);
            // Smoothed over its neighbours. One column is 55 ms, and a
            // consonant lands in a single one: drawn straight, the row is a
            // comb of spikes; rounded as a hill, it is a shape. The contour
            // below still uses the raw peak, so nothing is hidden by this.
            let level = (tape_level(tape, index) * (1.0 - rest) + arc * rest).clamp(0.0, 1.0);
            let peak = (contour[index] * (1.0 - rest) + arc * rest).clamp(0.0, 1.0);
            let band = (cell.band * (1.0 - rest) + 0.5 * rest).clamp(0.0, 1.0);
            let pitch = (cell.pitch * (1.0 - rest) + 0.5 * rest).clamp(0.0, 1.0);
            // The tape fades out towards its oldest end and is brightest at the
            // live edge, so the row reads as flowing in rather than as a chart
            // that happens to be moving. The arc, being still, is dimmed at both
            // ends instead: it has no direction to show.
            let tail = 0.4 + 0.6 * position;
            let soft = 0.55 + 0.45 * (std::f32::consts::PI * position).sin();
            column_of(level, band, pitch, peak, tail * (1.0 - rest) + soft * rest)
        })
        .collect()
}

/// One column's geometry and colour: the bar mirrored about the middle line,
/// filled from the colour of the band it came from, and its contour marks when
/// the peak still stands clear of the bar. `fade` dims the ends of the window.
fn column_of(level: f32, band: f32, pitch: f32, contour: f32, fade: f32) -> Column {
    let level = level.clamp(0.0, 1.0);
    let fade = fade.clamp(0.0, 1.0);
    let tone = pitch.clamp(0.0, 1.0);
    let (height, top, _) = bar_edges(level);
    Column {
        top,
        height,
        // The spectrum owns most of the colour; intonation tilts it, so a rising
        // voice brightens towards pale mint and a low one fills from a deeper
        // teal. Two features, one bar, nothing extra to draw.
        lit: mix(mix(MINT_LIGHT, MINT_PALE, band), MINT_PALE, 0.3 * tone),
        deep: mix(
            mix(MINT_DEEP, MINT_LIGHT, band * 0.85),
            MINT_DEEP,
            0.3 * (1.0 - tone),
        ),
        alpha: ((110.0 + 154.0 * level) * fade).clamp(0.0, 240.0) as u32,
        cap: (contour > level + 0.12).then(|| Caps {
            above: cap_top(contour, true),
            below: cap_top(contour, false),
            alpha: (112.0 * fade) as u32,
        }),
    }
}

/// One resolved column as a picture: the bar, and its contour marks.
fn column_element(column: Column) -> AnyElement {
    let mut cell = div().relative().w(px(WAVE_BAR)).h(px(WAVE_COLUMN)).child(
        div()
            .absolute()
            .left(px(0.))
            .top(px(column.top))
            .w(px(WAVE_BAR))
            .h(px(column.height))
            .rounded(px(WAVE_BAR / 2.0))
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgba((column.lit << 8) | column.alpha), 0.),
                linear_color_stop(rgba((column.deep << 8) | column.alpha), 1.),
            )),
    );
    if let Some(caps) = column.cap {
        cell = cell
            .child(cap_mark(caps.above, caps.alpha))
            .child(cap_mark(caps.below, caps.alpha));
    }
    cell.into_any_element()
}

/// One column on its way into the loading ring: where it sits, how big it is, and
/// how bright. At collapse 0 these are exactly the tape's own columns.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Folded {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    lit: u32,
    deep: u32,
    alpha: u32,
}

/// The row folded into the loading ring.
///
/// The ring is made of the tape's own columns: each one leaves its place in the
/// row, travels to a point on a circle and shrinks to a dot, so the waveform
/// bends into a spinner instead of being replaced by one. The light that orbits
/// it is the working light of the resting arc, wrapped onto the circle: it says
/// the words are being worked on with a position rather than a pulse, and a
/// position cannot be mistaken for a level.
fn folded_columns(columns: &[Column], phase: f32, collapse: f32) -> Vec<Folded> {
    let fold = collapse.clamp(0.0, 1.0);
    let count = columns.len().max(1);
    let step = std::f32::consts::TAU / count as f32;
    columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let level = ((column.height - BAR_MIN) / BAR_SPAN).clamp(0.0, 1.0);
            let angle = step * index as f32 - std::f32::consts::FRAC_PI_2;
            let ring_x = WAVE_VIEW / 2.0 + RING_RADIUS * angle.cos();
            let ring_y = WAVE_COLUMN / 2.0 + RING_RADIUS * angle.sin();
            let row_x = WAVE_BAR / 2.0 + WAVE_PITCH * index as f32;
            let row_y = column.top + column.height / 2.0;
            // A dot is square: the bar's width becomes its height too, so the
            // column shrinks to one point instead of to a line.
            let dot = RING_DOT + RING_DOT_SPAN * level;
            let width = WAVE_BAR + (dot - WAVE_BAR) * fold;
            let height = column.height + (dot - column.height) * fold;
            let x = row_x + (ring_x - row_x) * fold;
            let y = row_y + (ring_y - row_y) * fold;
            let head = ring_head(index as f32 / count as f32, phase);
            let alpha = column.alpha as f32 * (1.0 - fold) + head * RING_ALPHA * fold;
            Folded {
                left: x - width / 2.0,
                top: y - height / 2.0,
                width,
                height,
                lit: column.lit,
                deep: column.deep,
                alpha: alpha.clamp(0.0, 255.0) as u32,
            }
        })
        .collect()
}

/// How bright one point of the ring is while the loading light passes it: a
/// narrow gaussian around the head, wrapped at the seam so the light does not
/// blink out where the circle closes.
fn ring_head(position: f32, phase: f32) -> f32 {
    let head = (phase * RING_SPIN / std::f32::consts::TAU).rem_euclid(1.0);
    let distance = (position - head).abs();
    let distance = distance.min(1.0 - distance);
    (0.22 + 0.78 * (-(distance / RING_HEAD).powi(2)).exp()).clamp(0.0, 1.0)
}

/// One folded column as a picture: a bar, or the dot it becomes on the ring.
fn folded_element(folded: Folded) -> AnyElement {
    div()
        .absolute()
        .left(px(folded.left))
        .top(px(folded.top))
        .w(px(folded.width))
        .h(px(folded.height))
        .rounded(px(folded.width / 2.0))
        .bg(linear_gradient(
            180.,
            linear_color_stop(rgba((folded.lit << 8) | folded.alpha), 0.),
            linear_color_stop(rgba((folded.deep << 8) | folded.alpha), 1.),
        ))
        .into_any_element()
}

/// One contour mark, above the bar or below it.
fn cap_mark(top: f32, alpha: u32) -> AnyElement {
    div()
        .absolute()
        .left(px(0.))
        .top(px(top))
        .w(px(WAVE_BAR))
        .h(px(CAP_HEIGHT))
        .rounded(px(CAP_HEIGHT / 2.0))
        .bg(rgba((MINT << 8) | alpha))
        .into_any_element()
}

fn short(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= 28 {
        flat
    } else {
        flat.chars().take(27).collect::<String>() + "…"
    }
}

impl Render for WisperApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shape = self.shape();
        // The waveform's motion, one eased step for this frame.
        self.advance_wave();
        // A shape change is one movement: the card's size and how far the
        // options are out ease together, so opening and closing never snap.
        let to_expand = match shape {
            Shape::Rest => 0.,
            _ => 1.,
        };
        self.advance(self.card_size(), to_expand, window);
        // The live waveform is motion, not state: the processing pulse is a
        // sine over the clock and the bars read meter frames that can change
        // without a state change of their own. Asking for frames while a turn
        // is live keeps the render loop sampling them — without that the pulse
        // froze at its first sample and a quiet meter read as a still frame.
        if shape == Shape::Live {
            window.request_animation_frame();
        }
        // GPUI reports hover only while the window is key, and a non-activating
        // panel never is: hover-in arrived, hover-out never did, and the pill
        // stayed open after the pointer left. The pointer's own position is the
        // only source that keeps working here, so it is polled — and it also
        // decides when the frame's transparent margin turns click-through.
        if !self.watching {
            self.watching = true;
            cx.spawn_in(window, async move |this, cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let crossed = this.update_in(cx, |this, window, cx| {
                    // The paste's focus wait reads the frontmost app every few
                    // milliseconds; on the main thread it is a property read
                    // instead of a process per poll.
                    crate::host::refresh_frontmost();
                    // A pill that follows the eyes: when the pointer moves to
                    // another display the notch goes with it, before hover is
                    // measured against the old frame. A display crossing is also
                    // a backing-scale crossing: GPUI caches the display's scale
                    // factor and re-reads it only from a platform resize or move
                    // callback, and the move callback lands before the window
                    // server has finished the crossing, so it records the scale
                    // of the display being left. Without the resync a pill moved
                    // from a 2x display to a 1x one keeps painting at 2x — the
                    // halved, and then unusable, card. The repair asks the
                    // content view to rebuild its drawable from the screen the
                    // window really is on, and a one-point resize and back goes
                    // through GPUI's own resize path to make it do so.
                    let stale = crate::ui::host_window::watch_scale(window);
                    let same_display = crate::ui::host_window::on_pointer_display(window);
                    let crossing = !same_display || stale;
                    if crossing {
                        if !same_display {
                            crate::ui::host_window::begin_cross(window);
                        }
                        crate::ui::host_window::place(
                            window,
                            WINDOW_W,
                            WINDOW_H,
                            crate::host::Placement::AboveDock,
                        );
                    }
                    let (width, height) = this.card_size();
                    let inside = crate::ui::host_window::pointer_over_card(window, width, height);
                    if this.click_through == inside {
                        this.click_through = !inside;
                        crate::ui::host_window::set_click_through(window, !inside);
                    }
                    this.hover(inside, cx);
                    crossing
                });
                if crossed.is_err() {
                    break;
                }
                let crossing = crossed.unwrap_or(false);
                if crossing {
                    // The crossing can repaint at the old display's scale before
                    // the resync lands; hold the pill transparent until the
                    // cached scale agrees with the display it moved to — or just
                    // reveal it again, because an invisible pill is worse than a
                    // brief doubled frame.
                    for _ in 0..25 {
                        cx.background_executor()
                            .timer(Duration::from_millis(12))
                            .await;
                        let settled = this
                            .update_in(cx, |_, window, _| {
                                !crate::ui::host_window::scale_mismatch(window).is_some()
                            })
                            .unwrap_or(true);
                        if settled {
                            break;
                        }
                    }
                    let _ = this.update_in(cx, |_, window, _| {
                        crate::ui::host_window::reveal(window);
                        true
                    });
                }
            })
            .detach();
        }
        let content: AnyElement = match shape {
            // Rest and hover are the same row at two ends of one reveal: at
            // rest only the mic is out.
            Shape::Rest | Shape::Hover => self.hover_card(cx),
            Shape::Live => self.live_card(cx),
            Shape::Notice => self.notice_card(),
        };
        div()
            .id("wisper-pill")
            .w(px(WINDOW_W))
            .h(px(WINDOW_H))
            .flex()
            .flex_col()
            .items_center()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
            .child(div().flex_1())
            .child(
                div()
                    .id("wisper-card")
                    .w(px(self.card.0))
                    .h(px(self.card.1))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(card())
                    .border_1()
                    .border_color(rgba(0xffffff14))
                    .overflow_hidden()
                    .child(content),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shapes_only_ever_grow_outwards() {
        assert!(REST.0 < HOVER.0 && HOVER.0 <= LIVE.0);
        assert!(REST.1 < HOVER.1 && HOVER.1 <= LIVE.1);
        assert!(LIVE.1 <= NOTICE.1);
    }

    #[test]
    fn the_closed_pill_stays_a_mark_rather_than_a_banner() {
        assert!(REST.0 <= 72.0);
        assert!(REST.1 <= 22.0);
    }

    #[test]
    fn the_pill_sits_on_the_dock_without_touching_it() {
        let bottom = px(900.);
        let dock = px(60.);
        let top = pill_top(bottom, dock);
        // The card's bottom edge is GAP_ABOVE_DOCK above the Dock's top edge.
        assert_eq!(top + px(WINDOW_H), bottom - dock - px(GAP_ABOVE_DOCK));
        // And never inside the Dock band, which would draw over it.
        assert!(top + px(WINDOW_H) <= bottom - dock);
        // A hidden Dock leaves the pill just above the display's bottom edge.
        assert_eq!(
            pill_top(bottom, px(0.)) + px(WINDOW_H),
            bottom - px(GAP_ABOVE_DOCK)
        );
    }

    #[test]
    fn the_capsule_never_looks_like_a_panel() {
        assert!(LIVE.1 <= 56.0);
        assert!(LIVE.0 <= 288.0);
    }

    #[test]
    fn a_bar_and_its_peak_caps_stay_inside_the_column() {
        for level in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let (_, top, bottom) = bar_edges(level);
            assert!(top >= 0.0 && bottom <= WAVE_COLUMN, "{level} spilled");
            assert!(cap_top(level, true) >= 0.0, "no room above at {level}");
            assert!(
                cap_top(level, false) + CAP_HEIGHT <= WAVE_COLUMN,
                "no room below at {level}"
            );
        }
    }

    #[test]
    fn a_bar_is_mirrored_about_the_middle_line() {
        let (_, top, bottom) = bar_edges(1.0);
        assert_eq!(top, WAVE_COLUMN - bottom);
    }

    #[test]
    fn the_tape_moves_one_reading_at_a_time() {
        let mut tape = [Slice::default(); WAVE_COLUMNS];
        for (index, slot) in tape.iter_mut().enumerate() {
            slot.level = index as f32 / 100.0;
        }
        push_slice(
            &mut tape,
            Slice {
                level: 0.9,
                band: 0.7,
                pitch: 0.5,
            },
        );
        assert_eq!(tape[0].level, 0.01, "the oldest reading left the row");
        assert_eq!(
            tape[WAVE_COLUMNS - 1].level,
            0.9,
            "the newest is at the edge"
        );
        assert_eq!(
            tape[WAVE_COLUMNS - 2].level,
            (WAVE_COLUMNS - 1) as f32 / 100.0,
            "the reading that was at the edge is now behind the new one"
        );
        let mut empty: [Slice; 0] = [];
        push_slice(&mut empty, Slice::default());
    }

    #[test]
    fn the_row_glides_and_never_jumps() {
        assert_eq!(scroll_offset(0.0, 0.0), 0.0);
        let half = scroll_offset(SLICE_SECONDS * 0.5, 0.0);
        assert!(half > 0.0 && half < WAVE_PITCH, "half a slice is {half}");
        // A slice of travel is exactly one column, so the reset to zero lands
        // where the tape already is.
        assert_eq!(scroll_offset(SLICE_SECONDS, 0.0), WAVE_PITCH);
        // The resting arc is not a tape, and does not scroll.
        assert_eq!(scroll_offset(SLICE_SECONDS * 0.5, 1.0), 0.0);
    }

    #[test]
    fn the_contour_covers_the_bars_beneath_it() {
        let mut tape = [Slice::default(); WAVE_COLUMNS];
        tape[10] = Slice {
            level: 0.8,
            band: 0.5,
            pitch: 0.5,
        };
        let contour = contour_of(&tape);
        for (index, peak) in contour.iter().enumerate().take(12).skip(9) {
            assert_eq!(*peak, 0.8, "the peak is not covered at {index}");
        }
        assert_eq!(contour[8], 0.0, "the contour ends where the sound does");
        for (index, (peak, slice)) in contour.iter().zip(tape.iter()).enumerate() {
            assert!(
                *peak >= slice.level,
                "the contour dipped under its bar at {index}"
            );
        }
    }

    #[test]
    fn the_resting_arc_is_an_arc() {
        assert!((arc_at(0.5) - 1.0).abs() < 0.001, "the arc has no peak");
        assert_eq!(arc_at(0.0), arc_at(1.0));
        assert!(arc_at(0.0) > 0.05, "the ends are dots, not nothing");
        // Up to the middle, and down again by the same amount.
        let mut last = 0.0;
        for step in 0..=10 {
            let level = arc_at(step as f32 / 20.0);
            assert!(level >= last, "the arc dips before its peak at {step}");
            last = level;
        }
        for step in 0..=10 {
            let position = step as f32 / 20.0;
            assert!(
                (arc_at(position) - arc_at(1.0 - position)).abs() < 1e-5,
                "the arc is lopsided at {position}"
            );
        }
        // The tape starts as the arc, not as a row of dots.
        let tape = resting_tape();
        assert_eq!(tape[0].level, arc_at(0.0));
        assert_eq!(tape[WAVE_COLUMNS / 2].level, arc_at(0.5));
    }

    #[test]
    fn the_working_light_runs_across_the_row() {
        let head = |phase: f32| {
            let mut best = (0.0, 0.0);
            for step in 0..=40 {
                let position = step as f32 / 40.0;
                let lift = arc_lift(position, phase, true);
                if lift > best.0 {
                    best = (lift, position);
                }
            }
            best.1
        };
        assert!(head(0.0) < 0.2, "the light starts at the left end");
        assert!(
            head(std::f32::consts::TAU * 0.5) > 0.4,
            "and travels across the row"
        );
        // Idle, the arc only breathes: every column moves together.
        assert_eq!(arc_lift(0.2, 0.0, false), arc_lift(0.8, 0.0, false));
        let breath = arc_lift(0.5, 1.0, false) / arc_lift(0.5, 4.0, false);
        assert!(
            breath > 0.8 && breath < 1.25,
            "breathing moved the row {breath}"
        );
    }

    #[test]
    fn a_frame_is_paler_higher_up_the_spectrum() {
        let low = reading(&[0.9, 0.0, 0.0, 0.0, 0.0], 0.9, 0.0);
        let high = reading(&[0.0, 0.0, 0.0, 0.0, 0.9], 0.9, 0.0);
        assert!((low.level - high.level).abs() < 0.001, "same loudness");
        assert!(low.band < 0.05 && high.band > 0.95, "{low:?} {high:?}");
        let quiet = reading(&[0.1, 0.0, 0.0, 0.0, 0.0], 0.1, 0.0);
        assert!(quiet.level < low.level, "a quiet frame is a short column");
        assert_eq!(
            reading(&[0.0; 5], 0.0, 0.0).level,
            0.0,
            "silence is silence"
        );
        assert!(
            reading(&[0.0; 5], 0.0, 0.0).band.is_finite(),
            "silence has a colour"
        );
    }

    #[test]
    fn intonation_is_an_octave_scale_with_an_unvoiced_middle() {
        assert_eq!(tone_of(0.0), 0.5, "no pitch sits in the middle");
        assert_eq!(tone_of(80.0), 0.0, "the bottom of a voice");
        assert_eq!(tone_of(400.0), 1.0, "the top of it");
        // An octave is the same distance everywhere, which is how it is heard.
        let low = tone_of(160.0) - tone_of(80.0);
        let high = tone_of(320.0) - tone_of(160.0);
        assert!((low - high).abs() < 0.001, "{low} and {high}");
        assert!(
            tone_of(120.0) < tone_of(300.0),
            "a higher voice is brighter"
        );
        assert_eq!(tone_of(20.0), 0.0, "below the range it clamps");
        assert_eq!(tone_of(900.0), 1.0, "and above it too");
    }

    #[test]
    fn pitch_moves_the_colour_but_not_the_height() {
        let low = column_of(0.6, 0.5, 0.0, 0.6, 1.0);
        let high = column_of(0.6, 0.5, 1.0, 0.6, 1.0);
        assert_eq!(low.height, high.height, "intonation is not loudness");
        assert_ne!(low.deep, high.deep, "a low voice fills deeper");
        assert_ne!(low.lit, high.lit, "and a high one lifts the bright end");
    }

    #[test]
    fn the_row_folds_into_a_ring_and_comes_back() {
        let tape = resting_tape();
        let columns = wave_columns(&tape, 1.0, 0.0, true);
        let row: Vec<Folded> = folded_columns(&columns, 0.0, 0.0);
        assert_eq!(row.len(), columns.len(), "the fold keeps every column");
        for (index, (folded, column)) in row.iter().zip(columns.iter()).enumerate() {
            assert!(
                (folded.left - WAVE_PITCH * index as f32).abs() < 0.001,
                "column {index} left the row"
            );
            assert!((folded.height - column.height).abs() < 0.001);
            assert_eq!(folded.alpha, column.alpha);
        }

        // Folded all the way, every dot is the same distance from the centre,
        // and nothing has escaped its column of the card.
        let ring = folded_columns(&columns, 1.7, 1.0);
        let centre = (WAVE_VIEW / 2.0, WAVE_COLUMN / 2.0);
        for folded in &ring {
            let x = folded.left + folded.width / 2.0;
            let y = folded.top + folded.height / 2.0;
            let radius = ((x - centre.0).powi(2) + (y - centre.1).powi(2)).sqrt();
            assert!(
                (radius - RING_RADIUS).abs() < 0.01,
                "a dot sat {radius} from the centre"
            );
            assert!(
                (folded.width - folded.height).abs() < 0.001,
                "a dot is square"
            );
            assert!(folded.width >= RING_DOT && folded.width <= RING_DOT + RING_DOT_SPAN);
            assert!(folded.left >= 0.0 && folded.left + folded.width <= WAVE_VIEW);
            assert!(folded.top >= 0.0 && folded.top + folded.height <= WAVE_COLUMN);
            assert!(folded.alpha <= 255);
        }

        // Halfway, every column is between the two: no jump, and no NaN.
        for folded in folded_columns(&columns, 0.9, 0.5) {
            assert!(folded.left.is_finite() && folded.top.is_finite());
            assert!(folded.width.is_finite() && folded.height.is_finite());
        }
    }

    #[test]
    fn the_loading_light_orbits_the_ring() {
        let head = |phase: f32| {
            let mut best = (0.0, 0.0);
            for step in 0..=60 {
                let position = step as f32 / 60.0;
                let alpha = ring_head(position, phase);
                if alpha > best.0 {
                    best = (alpha, position);
                }
            }
            best.1
        };
        assert!(head(0.0) < 0.1, "the light starts at the seam");
        let quarter = head(std::f32::consts::TAU * 0.5 / RING_SPIN);
        assert!(quarter > 0.4, "and travels: it was at {quarter}");
        // It wraps rather than blinking out where the circle closes.
        assert!(
            ring_head(1.0, 0.0) > 0.9,
            "the seam is one point, not an edge"
        );
        assert!(ring_head(0.0, 0.0) > 0.9);
        // And the tail is always somewhere: the ring is never invisible.
        for step in 0..=20 {
            assert!(ring_head(step as f32 / 20.0, 2.2) >= 0.22);
        }
    }

    #[test]
    fn a_mix_stays_between_its_two_colours() {
        assert_eq!(mix(0x000000, 0xffffff, 0.0), 0x000000);
        assert_eq!(mix(0x000000, 0xffffff, 1.0), 0xffffff);
        assert_eq!(mix(0x000000, 0xffffff, 0.5), 0x808080);
        assert_eq!(mix(0x8fe3c6, 0x8fe3c6, 0.7), 0x8fe3c6);
        assert_eq!(mix(0xffffff, 0x000000, -2.0), 0xffffff, "amounts clamp");
    }

    #[test]
    fn the_row_never_paints_outside_its_column() {
        // A sweep of tapes, from silence to a full-scale vowel, through the
        // arc and the working light: nothing may leave the column, go NaN, or
        // ask for an alpha the colour cannot carry.
        let mut tape = [Slice::default(); WAVE_COLUMNS];
        for step in 0..40 {
            for (index, cell) in tape.iter_mut().enumerate() {
                let wobble = ((index * 7 + step * 13) % 11) as f32 / 10.0;
                cell.level = ((step as f32 / 40.0) * wobble).clamp(0.0, 1.0);
                cell.band = wobble;
            }
            for idle in [0.0, 0.5, 1.0] {
                for polishing in [false, true] {
                    for phase in [0.0, 1.7, 4.4] {
                        for column in wave_columns(&tape, idle, phase, polishing) {
                            assert!(column.top.is_finite() && column.height.is_finite());
                            assert!(column.top >= 0.0, "bar above the column");
                            assert!(
                                column.top + column.height <= WAVE_COLUMN,
                                "bar below the column"
                            );
                            assert!(column.alpha <= 240);
                            if let Some(caps) = column.cap {
                                assert!(caps.above >= 0.0, "cap above the column");
                                assert!(
                                    caps.below + CAP_HEIGHT <= WAVE_COLUMN,
                                    "cap below the column"
                                );
                                assert!(caps.alpha <= 153);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_row_fits_inside_the_live_pill() {
        // The tape, its dot, the three gaps, the two round buttons and the
        // card's padding. The row is clipped by its window, so a tape a point
        // too wide would lose its newest reading — the end that matters.
        let row = WAVE_DOT + WAVE_GAP + WAVE_VIEW;
        let buttons = 24.0 * 2.0;
        let gaps = 8.0 * 3.0;
        let padding = 12.0 * 2.0;
        assert!(
            row + buttons + gaps + padding <= LIVE.0,
            "the live row is wider than the pill"
        );
        assert!(WAVE_COLUMN + CAP_GAP + CAP_HEIGHT <= LIVE.1);
    }

    #[test]
    fn a_notice_is_one_short_line() {
        assert_eq!(short("Pasted ✓"), "Pasted ✓");
        let long = "x".repeat(120);
        assert!(short(&long).chars().count() <= 28);
        assert!(short("a\n b\tc").contains(' '));
    }
}
