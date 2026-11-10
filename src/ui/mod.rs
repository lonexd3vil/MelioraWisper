//! MelioraWisper's pill, drawn by the GPU.
//!
//! The pill is a notch, not a panel. At rest it is a 64 × 18 capsule with one
//! mic glyph — closed and quiet, so it reads as a mark rather than a banner.
//! Hovering anywhere in its window opens it to 100 × 32 and reveals the three
//! options (dictate, history, settings), and hovering an option names it.
//! Dictating opens it to 168 × 38 with a live waveform and two round buttons:
//! ✓ commits (paste into the focused field, keep the text on the clipboard),
//! ✕ discards.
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
pub const REST: (f32, f32) = (64., 18.);
pub const HOVER: (f32, f32) = (100., 32.);
pub const LIVE: (f32, f32) = (168., 38.);
/// A notice gets three lines: the desktop's refusal sentences are long, and a
/// notch that truncates them mid-word is not an honest status.
pub const NOTICE: (f32, f32) = (232., 52.);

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

/// The waveform with no audio behind it: a still arc, tallest in the middle.
///
/// It is held as bar levels rather than heights so a silence can be *eased*
/// into it like any other target, instead of snapping from a decaying row to a
/// frozen one.
const RESTING: [f32; 9] = [0.14, 0.33, 0.57, 0.81, 1.0, 0.81, 0.57, 0.33, 0.14];

/// The column each bar is drawn in. A bar is mirrored about that column's
/// middle line — it grows equally up and down, the way a waveform does — and
/// the space above and below is what a peak cap needs.
const WAVE_COLUMN: f32 = 26.;
/// The shortest bar, and how much height full scale adds to it. The mirroring
/// and the caps both read from these, so a tall voice still leaves the column
/// its cap room.
const BAR_MIN: f32 = 3.;
const BAR_SPAN: f32 = 13.;
const CAP_HEIGHT: f32 = 1.5;
const CAP_GAP: f32 = 1.6;
/// How long a peak cap stays put after a bar falls under it, then how fast it
/// falls once the hold expires.
const PEAK_HOLD_SECONDS: f32 = 0.45;
const PEAK_FALL_SECONDS: f32 = 0.55;

const INK: u32 = 0xf1f2f7;
const INK_3: u32 = 0x858994;
const MINT: u32 = 0x8fe3c6;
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
    is_speaking: bool,
    /// The nine bar levels as drawn, eased toward the meter's shape every
    /// frame, and the peak each bar has reached, with the hold left on it.
    bars: [f32; 9],
    peaks: [f32; 9],
    peak_holds: [f32; 9],
    /// When the bars last advanced, and the processing pulse's phase.
    bars_at: Option<Instant>,
    pulse: f32,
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
            is_speaking: false,
            bars: RESTING,
            peaks: [0.0; 9],
            peak_holds: [0.0; 9],
            bars_at: None,
            pulse: 0.0,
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
                crate::host::place_at_pointer(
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
                // `advance_bars`, which already owns the animation clock.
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
                } = frame;
                self.levels = bands;
                self.rms = rms;
                self.is_speaking = is_speaking;
            }
            UiEvent::Interim(text) => {
                self.interim = text;
            }
            UiEvent::Dictation(DictationEvent::Listening) => {
                self.interim.clear();
                self.polished.clear();
                self.pasted = false;
                self.notice = None;
                // A new turn starts with no history: a peak cap held over from
                // the last dictation would claim a loudness this one has not
                // reached yet.
                self.peaks = [0.0; 9];
                self.peak_holds = [0.0; 9];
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

    /// Advance the waveform's own motion: one eased step per frame.
    ///
    /// The meter hands over samples, not motion: a bar set straight from each
    /// sample steps through the last sixty readings, and a bar eased toward them
    /// moves. The easing has the same asymmetry the meter itself has — quick up,
    /// slow down — so a syllable lands and a pause decays, and a silence settles
    /// into the resting arc instead of collapsing to a dotted line.
    fn advance_bars(&mut self) {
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
        // the absence of frames rather than a flat one. Holding the shape for a
        // moment keeps a comma from flickering the arc back in.
        let silent = if listening {
            !self
                .heard_at
                .is_some_and(|at| at.elapsed() < Duration::from_millis(140))
        } else {
            self.rms <= 0.001 && self.levels.iter().all(|level| *level <= 0.001)
        };
        let targets = wave_targets(&self.levels, self.rms, silent);
        for (index, target) in targets.into_iter().enumerate() {
            let bar = &mut self.bars[index];
            let tau = if target > *bar { 0.045 } else { 0.16 };
            let step = 1.0 - (-elapsed / tau).exp();
            *bar += (target - *bar) * step;
            let (peak, hold) = hold_peak(self.peaks[index], self.peak_holds[index], *bar, elapsed);
            self.peaks[index] = peak;
            self.peak_holds[index] = hold;
        }
    }

    /// Nine mirrored bars, level-shaped, mint, each under a peak cap. With no
    /// meter frames yet — the desktop is still opening the mic, or its gate is
    /// closed — the resting arc keeps the pill reading as a waveform instead of
    /// a row of dots, and the first real level eases it into the live shape.
    /// While polishing the wave is mid-transcription: a slow breathing pulse
    /// says "working" rather than freezing into a flat row, and the mic is
    /// closed so the pulse is the only truthful motion.
    ///
    /// The five bands are sampled at nine positions, so the row is a smooth
    /// spectrum rather than five heights repeated across it, and the drawn
    /// levels are eased in `advance_bars` rather than set straight from the
    /// last frame — a bar copied from a 60 Hz sample reads as a staircase.
    fn waveform(&self, polishing: bool) -> AnyElement {
        let bars: Vec<AnyElement> = if polishing {
            let height = 5.0 + 3.0 * self.pulse.sin();
            (0..self.bars.len()).map(|_| pulse_bar(height)).collect()
        } else {
            self.bars
                .iter()
                .zip(self.peaks)
                .map(|(bar, peak)| live_bar(bar.clamp(0.0, 1.0), peak.clamp(0.0, 1.0)))
                .collect()
        };
        div()
            .flex()
            .items_center()
            .gap(px(3.))
            .child(div().w(px(4.)).h(px(4.)).rounded_full().bg(rgba(
                if self.is_speaking || self.hands_free {
                    (MINT << 8) | 0xff
                } else {
                    (INK_3 << 8) | 0xff
                },
            )))
            .children(bars)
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

/// The peak cap and its hold after one frame.
///
/// A bar that has just risen lifts its cap at once; the cap then sits still for
/// [PEAK_HOLD_SECONDS] and falls slowly after that. Without the hold a fast
/// passage leaves nothing readable, and without the fall a single loud syllable
/// would mark the row for the rest of the turn.
fn hold_peak(peak: f32, hold: f32, bar: f32, elapsed: f32) -> (f32, f32) {
    if bar >= peak {
        return (bar, PEAK_HOLD_SECONDS);
    }
    if hold > 0.0 {
        return (peak, (hold - elapsed).max(0.0));
    }
    let step = 1.0 - (-elapsed / PEAK_FALL_SECONDS).exp();
    let fell = peak + (bar - peak) * step;
    (fell.max(bar), 0.0)
}

/// The mint a bar is filled with: brightest at its top, so the row reads as
/// lit rather than painted, and dimmer with each level, so a loud syllable
/// outshines a quiet one without changing hue.
fn bar_fill(alpha: u32) -> gpui::Background {
    linear_gradient(
        180.,
        linear_color_stop(rgba((0xa9f0d6 << 8) | alpha), 0.),
        linear_color_stop(rgba((0x4f9e83 << 8) | alpha), 1.),
    )
}

/// One bar of the live waveform, in its own column: the mirrored bar, and the
/// peak cap above and below it when the peak still stands clear of the bar.
fn live_bar(level: f32, peak: f32) -> AnyElement {
    let (height, top, _) = bar_edges(level);
    let alpha = 0x77 + (0x55 as f32 * level.clamp(0.0, 1.0)) as u32;
    let mut column = div().relative().w(px(3.)).h(px(WAVE_COLUMN)).child(
        div()
            .absolute()
            .left(px(0.))
            .top(px(top))
            .w(px(3.))
            .h(px(height))
            .rounded(px(1.5))
            .bg(bar_fill(alpha)),
    );
    if peak > level + 0.06 {
        column = column
            .child(peak_cap(peak, true))
            .child(peak_cap(peak, false));
    }
    column.into_any_element()
}

/// One peak-hold mark, above the bar or below it.
fn peak_cap(peak: f32, above: bool) -> AnyElement {
    div()
        .absolute()
        .left(px(0.))
        .top(px(cap_top(peak, above)))
        .w(px(3.))
        .h(px(CAP_HEIGHT))
        .rounded(px(0.75))
        .bg(rgba((MINT << 8) | 0x99))
        .into_any_element()
}

/// One bar of the processing pulse: the same mirrored column, dim, no cap. The
/// mic is closed while it shows, so it is the only motion the pill has.
fn pulse_bar(height: f32) -> AnyElement {
    let height = height.clamp(BAR_MIN, WAVE_COLUMN);
    div()
        .relative()
        .w(px(3.))
        .h(px(WAVE_COLUMN))
        .child(
            div()
                .absolute()
                .left(px(0.))
                .top(px((WAVE_COLUMN - height) / 2.0))
                .w(px(3.))
                .h(px(height))
                .rounded(px(1.5))
                .bg(rgba((MINT << 8) | 0x59)),
        )
        .into_any_element()
}

/// The nine bar targets for one meter reading.
///
/// The five bands are sampled at nine positions across the row, so a band that
/// is loud fills the bars around it instead of repeating the same height five
/// times; the whole row is then scaled by how loud the frame is overall, so a
/// quiet word is a short row and a loud one fills the pill. With nothing to
/// show, the target is the resting arc.
fn wave_targets(levels: &[f32; 5], rms: f32, silent: bool) -> [f32; 9] {
    let presence = 0.6 + 0.4 * rms.clamp(0.0, 1.0);
    std::array::from_fn(|index| {
        if silent {
            return RESTING[index];
        }
        let position = index as f32 * (levels.len() - 1) as f32 / (RESTING.len() - 1) as f32;
        let low = position.floor() as usize;
        let high = (low + 1).min(levels.len() - 1);
        let blend = position - low as f32;
        let low_level = levels[low].clamp(0.0, 1.0);
        let high_level = levels[high].clamp(0.0, 1.0);
        ((low_level + (high_level - low_level) * blend) * presence).clamp(0.0, 1.0)
    })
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
        self.advance_bars();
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
                    let stale = crate::host::watch_scale(window);
                    let same_display = crate::host::on_pointer_display(window);
                    let crossing = !same_display || stale;
                    if crossing {
                        if !same_display {
                            crate::host::begin_cross(window);
                        }
                        crate::host::place_at_pointer(
                            window,
                            WINDOW_W,
                            WINDOW_H,
                            crate::host::Placement::AboveDock,
                        );
                    }
                    let (width, height) = this.card_size();
                    let inside = crate::host::pointer_over_card(window, width, height);
                    if this.click_through == inside {
                        this.click_through = !inside;
                        crate::host::set_click_through(window, !inside);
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
                                !crate::host::scale_mismatch(window).is_some()
                            })
                            .unwrap_or(true);
                        if settled {
                            break;
                        }
                    }
                    let _ = this.update_in(cx, |_, window, _| {
                        crate::host::reveal(window);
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
    fn a_peak_cap_holds_then_falls_to_the_bar() {
        let (lifted, hold) = hold_peak(0.0, 0.0, 0.8, 0.016);
        assert_eq!(lifted, 0.8, "a rising bar lifts its cap at once");
        assert!(hold > 0.0);

        let (held, remaining) = hold_peak(lifted, hold, 0.2, 0.016);
        assert_eq!(held, lifted, "the cap does not move while it holds");
        assert!(remaining < hold, "the hold has to run down");

        let (fallen, _) = hold_peak(held, 0.0, 0.2, 0.2);
        assert!(fallen < held, "the cap never falls once the hold is over");
        assert!(fallen >= 0.2, "the cap fell under the bar it marks");
    }

    #[test]
    fn a_loud_band_fills_the_bars_around_it() {
        // The third band is the mask of a vowel: the bars over it are the tall
        // ones, and the ends of the row stay down. Five heights repeated across
        // nine bars would make every bar of the loud end equal.
        let mut levels = [0.0; 5];
        levels[2] = 0.9;
        let targets = wave_targets(&levels, 0.9, false);
        let peak = targets.iter().copied().fold(f32::MIN, f32::max);
        assert_eq!(peak, targets[4], "the loud band is the middle of the row");
        assert!(targets[3] < targets[4] && targets[5] < targets[4]);
        assert!(
            targets[0] <= targets[2] && targets[2] < targets[3] && targets[3] < targets[4],
            "the row slopes into its peak: {targets:?}"
        );
        assert!(peak <= 1.0);
    }

    #[test]
    fn a_quiet_frame_is_a_short_row_and_a_silence_is_the_arc() {
        let mut levels = [0.0; 5];
        levels[2] = 0.9;
        let loud = wave_targets(&levels, 0.9, false)[4];
        let quiet = wave_targets(&levels, 0.0, false)[4];
        assert!(quiet < loud, "{quiet} was not under {loud}");
        assert_eq!(wave_targets(&[0.0; 5], 0.0, true), RESTING);
    }

    #[test]
    fn a_notice_is_one_short_line() {
        assert_eq!(short("Pasted ✓"), "Pasted ✓");
        let long = "x".repeat(120);
        assert!(short(&long).chars().count() <= 28);
        assert!(short("a\n b\tc").contains(' '));
    }
}
