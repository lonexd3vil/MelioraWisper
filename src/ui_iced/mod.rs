//! MelioraWisper's pill, drawn by iced.
//!
//! The pill is a notch, not a panel: a fixed 300 × 64 transparent frame at the
//! bottom of the display, in which the card grows out of a 68 × 20 capsule —
//! closed and quiet at rest — to the options (106 × 34), to a live waveform with
//! ✓ and ✕ (220 × 44), to a notice (244 × 56). The card is drawn bottom-centred
//! inside the fixed frame, so no native edge ever resizes, and the frame's
//! transparent margin is turned click-through so a click meant for the app beside
//! the pill lands there.
//!
//! This is the same surface the GPUI build had, ported to iced: the tape math
//! lives in `wave.rs` as pure functions, the host calls go through
//! `host_adapter.rs`, and the core is untouched — it still reports through
//! `EventSink`, so this view never calls the desktop.

pub mod host_adapter;
pub mod wave;

pub use core_events::install;

use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::canvas::{self, Canvas, Frame, Geometry, Path, Stroke, Text};
use iced::{
    alignment, keyboard, mouse, time, window, window::Id, Alignment, Color, Element, Font, Length,
    Point, Rectangle, Renderer, Size, Subscription, Task, Theme,
};

use crate::core::clipboard::ClipboardHistory;
use crate::core::dictation::{history_text, DictationManager, TurnPhase};
use crate::core::history::History;
use crate::core::{DictationEvent, EventSink, LevelFrame, SessionState, ShellEvent, UiEvent};
use crate::host;
use wave::{Slice, COLUMNS, SLICE_SECONDS};

/// The frame the window is opened at: the widest card plus a margin.
pub const WINDOW_W: f32 = 300.;
pub const WINDOW_H: f32 = 64.;

/// How often the pill checks which display the pointer is on.
const FOLLOW_EVERY: Duration = Duration::from_millis(250);

/// Clear space around the card inside its window, for the hover halo and the
/// rim's antialiasing.
/// No slack: the window is the pill, so the pointer can only be over the card
/// when it is over the pill. A margin here is what made the frame react where
/// nothing was drawn.
const FIT_MARGIN: f32 = 0.;

/// A theme whose window clear is transparent.
///
/// iced fills the window with `palette.background` before drawing the view, so
/// `Theme::Dark` painted an opaque rectangle behind the pill: that rectangle is
/// the dark box around it. The pill draws its own surface, so nothing reads
/// this colour.
pub fn clear_theme() -> Theme {
    let mut palette = iced::theme::Palette::DARK;
    palette.background = Color::TRANSPARENT;
    Theme::Custom(std::sync::Arc::new(iced::theme::Custom::new(
        "Meliora Wisper".to_string(),
        palette,
    )))
}

/// At rest a closed mark; hover the options; live the tape and two buttons.
const REST: (f32, f32) = (68., 20.);
const HOVER: (f32, f32) = (106., 34.);
const LIVE: (f32, f32) = (220., 44.);
const NOTICE: (f32, f32) = (244., 56.);

/// The system text size as a ratio of the default, read at the moment a shape
/// is chosen so the notice follows the user's setting.
fn text_scale() -> f32 {
    crate::host::text_scale()
}

/// How long a shape change takes: short enough to feel like a response, long
/// enough to read as one movement rather than a jump.
const SHAPE_TWEEN: f32 = 0.2;

/// The gap above the Dock, and what to assume when the host cannot measure it.
pub const GAP_ABOVE_DOCK: f32 = 10.;

const INK: Color = Color::from_rgba(0.945, 0.949, 0.969, 1.0);
const INK_3: Color = Color::from_rgba(0.522, 0.537, 0.580, 1.0);
const MINT: Color = Color::from_rgba(0.561, 0.890, 0.776, 1.0);
const MINT_DEEP: Color = Color::from_rgba(0.173, 0.427, 0.345, 1.0);
const MINT_LIGHT: Color = Color::from_rgba(0.561, 0.910, 0.800, 1.0);
const RED: Color = Color::from_rgba(1.0, 0.604, 0.604, 1.0);
const CARD_TOP: Color = Color::from_rgba(0.031, 0.031, 0.043, 0.96);
const CARD_BOTTOM: Color = Color::from_rgba(0.086, 0.086, 0.114, 0.97);
const RIM: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Rest,
    Hover,
    Live,
    Notice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    Dictate,
    History,
    Settings,
}

#[derive(Debug, Clone)]
struct Notice {
    text: String,
    bad: bool,
    at: Instant,
}

/// A shape change in flight: the card's size and how far the options are out,
/// so one tween keeps them from drifting apart.
#[derive(Debug, Clone, Copy)]
struct Tween {
    started: Instant,
    from: (f32, f32),
    to: (f32, f32),
    from_expand: f32,
    to_expand: f32,
}

/// The pieces the view needs from the core, kept together so the pump in
/// `main.rs` and the pill agree on what a turn is.
pub struct Core {
    pub dictation: Arc<DictationManager>,
    pub store: std::path::PathBuf,
}

#[derive(Debug, Clone)]
pub enum Message {
    Core(UiEvent),
    Tick,
    /// Re-place the pill on whichever display the pointer is on.
    Follow,
    Enter,
    Exit,
    Moved(Point),
    Pressed,
    Released,
    Click(Point),
    Feature(Feature),
    Escape,
    Window(Option<Id>),
}

pub struct Pill {
    core: Core,
    sink: EventSink,
    hotkey_label: String,

    session_ready: bool,
    status: String,
    status_bad: bool,

    shape: Shape,
    card: (f32, f32),
    expand: f32,
    tween: Option<Tween>,

    hovering: bool,
    cursor: Option<Point>,
    hover_feature: Option<Feature>,

    tape: [Slice; COLUMNS],
    slice: f32,
    pulse: f32,
    idle: f32,
    collapse: f32,
    heard_at: Option<Instant>,
    frame: LevelFrame,
    hands_free: bool,

    interim: String,
    polished: String,
    pasted: bool,
    fallback: bool,
    chunked: bool,
    last_app: String,

    notice: Option<Notice>,
    window: Option<Id>,
    /// The window's size as last asked of the host.
    fitted: Size,
    last_tick: Instant,
}

impl Pill {
    pub fn new(
        core: Core,
        sink: EventSink,
        hotkeys: Vec<crate::core::hotkey::HotkeyState>,
    ) -> Self {
        let now = Instant::now();
        Self {
            core,
            sink,
            hotkey_label: hotkeys
                .first()
                .map(|state| state.label.clone())
                .unwrap_or_default(),
            session_ready: false,
            status: "Waiting for Meliora…".to_string(),
            status_bad: false,
            shape: Shape::Rest,
            card: REST,
            expand: 0.0,
            tween: None,
            hovering: false,
            cursor: None,
            hover_feature: None,
            tape: wave::resting_tape(),
            slice: 0.0,
            pulse: 0.0,
            idle: 1.0,
            collapse: 0.0,
            heard_at: None,
            frame: LevelFrame::default(),
            hands_free: false,
            interim: String::new(),
            polished: String::new(),
            pasted: false,
            fallback: false,
            chunked: false,
            last_app: String::new(),
            notice: None,
            window: None,
            fitted: Size::new(WINDOW_W, WINDOW_H),
            last_tick: now,
        }
    }

    /// Put the pill back above the Dock on the display the pointer is on.
    fn replace(&self) -> Task<Message> {
        match self.window {
            Some(id) => {
                let frame = self.fitted;
                host_adapter::place(id, frame.width, frame.height).discard()
            }
            None => Task::none(),
        }
    }

    /// Size the window to the card it draws, plus the margin the hover halo
    /// needs, so the frame is only the pill and never a dark box around it.
    fn fit(&mut self) -> Task<Message> {
        let (w, h) = self.card;
        let size = Size::new((w + FIT_MARGIN).max(REST.0), (h + FIT_MARGIN).max(REST.1));
        match self.window {
            Some(id) => {
                if size == self.fitted {
                    return Task::none();
                }
                self.fitted = size;
                window::resize(id, size)
            }
            // No window yet. Do not record `fitted`: a fit that runs before
            // the window exists used to mark the size as applied, so the one
            // resize that mattered never happened and the frame stayed at the
            // 300 x 64 start size with the pill lost inside it.
            None => Task::none(),
        }
    }

    fn phase(&self) -> TurnPhase {
        self.core.dictation.phase()
    }

    /// The shape this state wants, before the tween.
    fn wanted(&self) -> Shape {
        if self.notice.is_some() {
            return Shape::Notice;
        }
        match self.phase() {
            TurnPhase::Listening | TurnPhase::Polishing => Shape::Live,
            _ if self.hovering => Shape::Hover,
            _ => Shape::Rest,
        }
    }

    fn shape_size(&self, shape: Shape) -> (f32, f32) {
        match shape {
            Shape::Rest => REST,
            Shape::Hover => HOVER,
            Shape::Live => LIVE,
            Shape::Notice => match &self.notice {
                Some(notice) => notice_size(&notice.text),
                None => (NOTICE.0 * text_scale(), NOTICE.1 * text_scale()),
            },
        }
    }

    fn retarget(&mut self) {
        let wanted = self.wanted();
        if wanted == self.shape && self.tween.is_none() {
            return;
        }
        self.shape = wanted;
        let to = self.shape_size(wanted);
        let to_expand = if wanted == Shape::Hover { 1.0 } else { 0.0 };
        self.tween = Some(Tween {
            started: Instant::now(),
            from: self.card,
            to,
            from_expand: self.expand,
            to_expand,
        });
    }

    fn set_notice(&mut self, text: impl Into<String>, bad: bool) {
        self.notice = Some(Notice {
            text: text.into(),
            bad,
            at: Instant::now(),
        });
        self.retarget();
    }

    fn record_target(&self) {
        host::refresh_frontmost();
        self.core.dictation.set_target(host::frontmost_app());
    }

    fn commit(&mut self) {
        match self.phase() {
            TurnPhase::Listening => self.core.dictation.finish(),
            TurnPhase::Polishing => {}
            _ => self.paste_current(),
        }
    }

    fn discard(&mut self) {
        match self.phase() {
            TurnPhase::Listening | TurnPhase::Polishing => self.core.dictation.cancel(),
            _ => {
                self.polished.clear();
                self.set_notice("Nothing to discard", false);
            }
        }
    }

    /// Paste the staged text into the app the turn started in.
    ///
    /// Runs on a worker: bringing the target forward and sending the keystroke
    /// are both blocking OS calls, and the pill must keep painting while they
    /// happen. Focus is waited for and its answer believed — a target that never
    /// comes forward gets no keystroke, because typing into whichever window does
    /// have focus is worse than leaving the words on the clipboard.
    fn paste_current(&mut self) {
        if self.polished.trim().is_empty() {
            self.set_notice("Nothing to paste — dictate first", true);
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
            let delivered = host::bring_forward(&app, 700);
            std::thread::sleep(Duration::from_millis(90));
            let inserted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                host::insert_text(&text, delivered)
            }));
            let displaced = match inserted {
                Ok(Ok(displaced)) => displaced,
                Ok(Err(message)) => {
                    sink(UiEvent::Dictation(DictationEvent::Failed { message }));
                    return;
                }
                Err(_) => {
                    sink(UiEvent::Dictation(DictationEvent::Failed {
                        message: "Wisper could not paste the words".to_string(),
                    }));
                    return;
                }
            };
            let mut history = History::new(&store);
            history.push(history_text(&interim, &text), app);
            ClipboardHistory::record(&store, displaced, &text);
            let _ = dictation.since_stop_requested();
            if delivered {
                sink(UiEvent::Dictation(DictationEvent::Pasted { text }));
            } else {
                sink(UiEvent::Dictation(DictationEvent::Failed {
                    message: "Copied — the app did not come forward. Press ⌘V to paste."
                        .to_string(),
                }));
            }
        });
    }

    /// Act on a click at `point`, in the window's own coordinates.
    fn take_click(&mut self, point: Point) {
        match self.hit(point) {
            Some(Hit::Commit) => self.commit(),
            Some(Hit::Discard) => self.discard(),
            Some(Hit::Feature(Feature::Dictate)) => {
                self.record_target();
                self.core.dictation.toggle();
                self.retarget();
            }
            Some(Hit::Feature(Feature::History)) => {
                self.set_notice("History is moving to the new window", false)
            }
            Some(Hit::Feature(Feature::Settings)) => {
                self.set_notice("Settings are moving to the new window", false)
            }
            None => {}
        }
    }

    // ---------- ticks ------------------------------------------------------

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().clamp(0.0, 0.1);
        self.last_tick = now;
        self.pulse += dt * std::f32::consts::TAU * 0.5;

        // A shape change is the only thing that moves the card's size.
        if let Some(tween) = self.tween {
            let t = ((now - tween.started).as_secs_f32() / SHAPE_TWEEN).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - t).powi(3);
            self.card = (
                tween.from.0 + (tween.to.0 - tween.from.0) * eased,
                tween.from.1 + (tween.to.1 - tween.from.1) * eased,
            );
            self.expand = tween.from_expand + (tween.to_expand - tween.from_expand) * eased;
            if t >= 1.0 {
                self.card = tween.to;
                self.expand = tween.to_expand;
                self.tween = None;
            }
        }

        // The tape takes a reading per slice and travels a pitch between them.
        if self.phase() == TurnPhase::Listening {
            self.slice += dt;
            while self.slice >= SLICE_SECONDS {
                self.slice -= SLICE_SECONDS;
                let live = wave::ease_toward(&self.tape, &self.frame);
                wave::push_slice(&mut self.tape, live);
            }
        }

        // A silence settles into the resting arc; words being polished fold the
        // row into the loading ring.
        let silent = self
            .heard_at
            .map(|heard| now.duration_since(heard) >= wave::IDLE_AFTER)
            .unwrap_or(true);
        let idle_target = if silent { 1.0 } else { 0.0 };
        self.idle += (idle_target - self.idle) * (dt / wave::IDLE_SECONDS).clamp(0.0, 1.0);
        let folding = if self.phase() == TurnPhase::Polishing {
            1.0
        } else {
            0.0
        };
        self.collapse += (folding - self.collapse) * (dt / wave::COLLAPSE_SECONDS).clamp(0.0, 1.0);

        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.at.elapsed() >= Duration::from_millis(2600))
        {
            self.notice = None;
        }
        self.retarget();
    }

    /// Whether a tick is needed at all: a resting pill paints nothing, so it
    /// should not be waking the window sixty times a second.
    fn wants_ticks(&self) -> bool {
        self.tween.is_some()
            || self.phase() == TurnPhase::Listening
            || self.phase() == TurnPhase::Polishing
            || self.notice.is_some()
    }

    // ---------- hits -------------------------------------------------------

    fn card_rect(&self) -> Rectangle {
        let (w, h) = self.card;
        let frame = self.fitted;
        Rectangle {
            x: (frame.width - w) / 2.0,
            y: frame.height - h,
            width: w,
            height: h,
        }
    }

    fn feature_centres(&self) -> [(Feature, Point); 3] {
        let card = self.card_rect();
        let centre = card.center();
        let out = 34.0 * self.expand;
        [
            (Feature::History, Point::new(centre.x - out, centre.y)),
            (Feature::Dictate, Point::new(centre.x, centre.y)),
            (Feature::Settings, Point::new(centre.x + out, centre.y)),
        ]
    }

    fn live_buttons(&self) -> (Point, Point) {
        let card = self.card_rect();
        (
            Point::new(card.x + card.width - 46.0, card.y + card.height / 2.0),
            Point::new(card.x + card.width - 22.0, card.y + card.height / 2.0),
        )
    }

    fn hit(&self, point: Point) -> Option<Hit> {
        match self.shape {
            Shape::Hover => {
                for (feature, centre) in self.feature_centres() {
                    if (point.x - centre.x).abs() <= 15.0 && (point.y - centre.y).abs() <= 17.0 {
                        return Some(Hit::Feature(feature));
                    }
                }
                None
            }
            Shape::Live if self.collapse < 0.5 => {
                let (commit, discard) = self.live_buttons();
                if (point.x - commit.x).powi(2) + (point.y - commit.y).powi(2) <= 13.0 * 13.0 {
                    return Some(Hit::Commit);
                }
                if (point.x - discard.x).powi(2) + (point.y - discard.y).powi(2) <= 13.0 * 13.0 {
                    return Some(Hit::Discard);
                }
                None
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Hit {
    Commit,
    Discard,
    Feature(Feature),
}

// ---------- update ---------------------------------------------------------

pub fn update(state: &mut Pill, message: Message) -> Task<Message> {
    match message {
        Message::Window(id) => {
            state.window = id;
            match id {
                Some(id) => Task::batch([
                    host_adapter::prepare(id, WINDOW_W, WINDOW_H).discard(),
                    // The window exists now: fit it to the card it draws.
                    state.fit(),
                ]),
                None => Task::none(),
            }
        }
        Message::Tick => {
            state.tick();
            state.fit()
        }
        Message::Follow => Task::batch([state.replace(), state.fit()]),
        Message::Enter => {
            // The frame is the pill, so entering the window is entering the
            // card. macOS delivers enter/exit to a window that is not key,
            // while move events are not reliably delivered at all.
            state.hovering = true;
            state.retarget();
            Task::none()
        }
        Message::Exit => {
            state.hovering = false;
            state.hover_feature = None;
            state.retarget();
            Task::none()
        }
        Message::Moved(point) => {
            state.cursor = Some(point);
            state.hover_feature = match state.hit(point) {
                Some(Hit::Feature(feature)) => Some(feature),
                _ => None,
            };
            // Only the visible pill reacts. The frame is the card plus a
            // few pixels of headroom for the size animation, so the pointer
            // can be inside the window and outside the pill: hover follows
            // the drawn capsule, not the frame.
            let over_card = state.card_rect().contains(point);
            if over_card != state.hovering {
                state.hovering = over_card;
                state.retarget();
            }
            Task::none()
        }
        Message::Pressed => Task::none(),
        Message::Released => {
            // The mouse area owns the press/release pair, so the click is
            // resolved here from the last pointer position the canvas reported.
            if let Some(point) = state.cursor {
                state.take_click(point);
            }
            Task::none()
        }
        Message::Click(point) => {
            state.take_click(point);
            Task::none()
        }
        Message::Feature(Feature::Dictate) => {
            state.record_target();
            state.core.dictation.toggle();
            state.retarget();
            Task::none()
        }
        Message::Feature(_) => Task::none(),
        Message::Escape => {
            state.discard();
            Task::none()
        }
        Message::Core(event) => {
            let quit = matches!(event, UiEvent::Shell(ShellEvent::Quit));
            // The chord is pressed where the eyes are: the notch moves to that
            // display before the turn starts, not just when the process does.
            let summon = matches!(event, UiEvent::Shell(ShellEvent::Press));
            apply_event(state, event);
            if quit {
                iced::exit()
            } else if summon {
                state.replace()
            } else {
                Task::none()
            }
        }
    }
}

/// The core's events, projected onto the pill. This is the one place that
/// decides what a turn means visually.
fn apply_event(state: &mut Pill, event: UiEvent) {
    match event {
        UiEvent::Session(session) => match session {
            SessionState::Waiting => {
                state.session_ready = false;
                state.status = "Waiting for Meliora…".to_string();
                state.status_bad = false;
            }
            SessionState::Ready { .. } => {
                state.session_ready = true;
                state.status = "Ready".to_string();
                state.status_bad = false;
            }
            SessionState::HealthOnly { error, reason } => {
                state.session_ready = false;
                state.status = if error.is_empty() {
                    format!("Dictation closed ({reason})")
                } else {
                    error
                };
                state.status_bad = true;
            }
            SessionState::Refused { message, .. } => {
                state.session_ready = false;
                state.status = message;
                state.status_bad = true;
            }
        },
        UiEvent::Levels(frame) => {
            let listening = state.phase() == TurnPhase::Listening;
            let empty = frame.rms <= 0.001 && frame.bands.iter().all(|band| *band <= 0.001);
            if listening && empty {
                return;
            }
            if !empty {
                state.heard_at = Some(Instant::now());
            }
            state.frame = frame;
        }
        UiEvent::Interim(text) => state.interim = text,
        UiEvent::Dictation(DictationEvent::Listening) => {
            state.interim.clear();
            state.polished.clear();
            state.pasted = false;
            state.notice = None;
            state.tape = wave::resting_tape();
            state.slice = 0.0;
            state.idle = 1.0;
            state.collapse = 0.0;
            state.retarget();
        }
        UiEvent::Dictation(DictationEvent::HandsFree { on }) => state.hands_free = on,
        UiEvent::Dictation(DictationEvent::Polishing { raw }) => {
            state.interim = raw.clone();
            // The polish is a blocking round trip to the Brain, so it runs on a
            // worker with the app the turn started in; the pill keeps painting
            // and hears the answer as another event.
            let manager = state.core.dictation.clone();
            std::thread::spawn(move || {
                let recorded = manager.target();
                let app = if recorded.is_empty() {
                    host::frontmost_app()
                } else {
                    recorded
                };
                manager.on_final(raw, app, false);
            });
            state.retarget();
        }
        UiEvent::Dictation(DictationEvent::Ready {
            raw,
            polished,
            app,
            fallback,
            chunked,
        }) => {
            state.interim = raw;
            state.polished = polished;
            state.last_app = app;
            state.pasted = false;
            state.fallback = fallback;
            state.chunked = chunked;
            state.paste_current();
            state.retarget();
        }
        UiEvent::Dictation(DictationEvent::Pasted { text }) => {
            state.polished = text;
            state.last_app.clear();
            state.hands_free = false;
            let mark = if state.chunked {
                "Dictation processed"
            } else if state.fallback {
                "Pasted — basic cleanup (Brain unreachable)"
            } else {
                "Pasted ✓"
            };
            state.set_notice(mark, false);
        }
        UiEvent::Dictation(DictationEvent::Copied { text }) => {
            let short = short(&text);
            state.set_notice(format!("Copied “{short}”"), false);
        }
        UiEvent::Dictation(DictationEvent::Cancelled) => {
            state.polished.clear();
            state.hands_free = false;
            state.set_notice("Discarded", false);
        }
        UiEvent::Dictation(DictationEvent::Failed { message }) => {
            state.status = message.clone();
            state.status_bad = true;
            state.pasted = false;
            state.set_notice(message, true);
        }
        UiEvent::Shell(shell) => {
            // The chord and the tray send verbs through the same sink as the
            // core, so they arrive here rather than through the view.
            match shell {
                ShellEvent::Press => {
                    state.record_target();
                    state.core.dictation.press();
                    state.retarget();
                }
                ShellEvent::Release => {
                    state.core.dictation.release();
                    state.retarget();
                }
                ShellEvent::Toggle => {
                    state.record_target();
                    state.core.dictation.toggle();
                    state.retarget();
                }
                ShellEvent::HotkeysChanged => {
                    let states = host::states();
                    if let Some(primary) = states.first() {
                        state.hotkey_label = primary.label.clone();
                        host::retitle_tray(&primary.label);
                    }
                }
                ShellEvent::Quit => {
                    // The application owns its own exit; `update` performs it.
                }
                ShellEvent::ShowSettings | ShellEvent::ShowHistory => {
                    state.set_notice("Settings are moving to the new window", false);
                }
                ShellEvent::ClearHistory | ShellEvent::ShowMenu { .. } => {}
            }
        }
    }
}

fn short(text: &str) -> String {
    let mut out: String = text.chars().take(28).collect();
    if text.chars().count() > 28 {
        out.push('…');
    }
    out
}

// ---------- subscription ---------------------------------------------------

pub fn subscription(state: &Pill) -> Subscription<Message> {
    let ticks = if state.wants_ticks() {
        time::every(Duration::from_millis(16)).map(|_| Message::Tick)
    } else {
        Subscription::none()
    };
    let follow = time::every(FOLLOW_EVERY).map(|_| Message::Follow);
    let keys = keyboard::on_key_press(|key, modifiers| match key {
        keyboard::Key::Named(keyboard::key::Named::Escape) => Some(Message::Escape),
        keyboard::Key::Character(c) if modifiers.command() => match c.as_str() {
            "q" => Some(Message::Feature(Feature::Settings)),
            _ => None,
        },
        _ => None,
    });
    Subscription::batch([ticks, follow, keys, Subscription::run(core_events::events)])
}

/// The core's channel, as a stream iced can subscribe to.
mod core_events {
    use futures::Stream;
    use std::sync::OnceLock;
    use tokio::sync::{mpsc::UnboundedReceiver, Mutex};

    use super::{Message, UiEvent};

    static EVENTS: OnceLock<Mutex<UnboundedReceiver<UiEvent>>> = OnceLock::new();

    /// Hand the receiver to the subscription. Called once, from `main`, before
    /// the application runs.
    pub fn install(receiver: UnboundedReceiver<UiEvent>) {
        let _ = EVENTS.set(Mutex::new(receiver));
    }

    pub fn events() -> impl Stream<Item = Message> {
        futures::stream::unfold((), |_| async {
            let receiver = EVENTS.get()?;
            let mut guard = receiver.lock().await;
            let event = guard.recv().await?;
            Some((Message::Core(event), ()))
        })
    }
}

// ---------- view ----------------------------------------------------------

pub fn view(state: &Pill) -> Element<'_, Message> {
    use iced::widget::mouse_area;

    let canvas = Canvas::new(PillCanvas::of(state))
        .width(Length::Fill)
        .height(Length::Fill);

    mouse_area(canvas)
        .on_enter(Message::Enter)
        .on_exit(Message::Exit)
        .on_move(Message::Moved)
        .on_press(Message::Pressed)
        .on_release(Message::Released)
        .into()
}

/// Everything the canvas draws, copied out of the state so `draw` never borrows
/// the app.
struct PillCanvas {
    card: Rectangle,
    shape: Shape,
    expand: f32,
    tape: [Slice; COLUMNS],
    slice: f32,
    idle: f32,
    collapse: f32,
    pulse: f32,
    hover_feature: Option<Feature>,
    notice: Option<(String, bool)>,
    status: String,
    status_bad: bool,
    ready: bool,
    hands_free: bool,
}

impl PillCanvas {
    fn of(state: &Pill) -> Self {
        Self {
            card: state.card_rect(),
            shape: state.shape,
            expand: state.expand,
            tape: state.tape,
            slice: state.slice,
            idle: state.idle,
            collapse: state.collapse,
            pulse: state.pulse,
            hover_feature: state.hover_feature,
            notice: state
                .notice
                .as_ref()
                .map(|notice| (notice.text.clone(), notice.bad)),
            status: state.status.clone(),
            status_bad: state.status_bad,
            ready: state.session_ready,
            hands_free: state.hands_free,
        }
    }
}

impl canvas::Program<Message> for PillCanvas {
    type State = ();

    fn update(
        &self,
        _state: &mut Self::State,
        event: canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> (canvas::event::Status, Option<Message>) {
        match event {
            canvas::Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                match cursor.position_in(bounds) {
                    Some(position) => (
                        canvas::event::Status::Captured,
                        Some(Message::Click(position)),
                    ),
                    None => (canvas::event::Status::Ignored, None),
                }
            }
            _ => (canvas::event::Status::Ignored, None),
        }
    }

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let card = self.card;
        if card.width < 1.0 || card.height < 1.0 {
            return vec![frame.into_geometry()];
        }
        let radius = (card.height / 2.0).min(card.width / 2.0);

        let capsule = Path::rounded_rectangle(
            Point::new(card.x + 0.5, card.y + 0.5),
            Size::new(card.width - 1.0, card.height - 1.0),
            radius.into(),
        );
        // The card is near-black glass: a top-to-bottom wash, then a 1pt rim as
        // its only edge.
        frame.fill(&capsule, CARD_BOTTOM);
        frame.fill_rectangle(
            Point::new(card.x + 1.0, card.y + 1.0),
            Size::new(card.width - 2.0, (card.height - 2.0) * 0.55),
            CARD_TOP,
        );
        frame.stroke(&capsule, Stroke::default().with_color(RIM).with_width(1.0));

        match self.shape {
            Shape::Rest => {
                self.draw_mic(&mut frame, card.center(), 1.0, INK);
                if self.hands_free {
                    frame.fill(
                        &Path::circle(Point::new(card.x + card.width - 10.0, card.y + 10.0), 2.2),
                        MINT,
                    );
                }
            }
            Shape::Hover => {
                let centre = card.center();
                let out = 34.0 * self.expand;
                let alpha = self.expand.clamp(0.0, 1.0);
                let paused = self.hands_free;
                let features = [
                    (Point::new(centre.x - out, centre.y), Feature::History),
                    (Point::new(centre.x, centre.y), Feature::Dictate),
                    (Point::new(centre.x + out, centre.y), Feature::Settings),
                ];
                for (point, feature) in features {
                    let named = self.hover_feature == Some(feature);
                    frame.fill(
                        &Path::circle(point, 13.0),
                        Color::from_rgba(1.0, 1.0, 1.0, if named { 0.10 } else { 0.0 }),
                    );
                    let ink = with_alpha(INK, alpha);
                    match feature {
                        Feature::Dictate if paused => {
                            self.draw_stop(&mut frame, point, ink);
                        }
                        Feature::Dictate => self.draw_mic(&mut frame, point, 1.0, ink),
                        Feature::History => self.draw_clock(&mut frame, point, ink),
                        Feature::Settings => self.draw_sliders(&mut frame, point, ink),
                    }
                }
            }
            Shape::Live => {
                if self.collapse > 0.5 {
                    self.draw_ring(&mut frame, card);
                } else {
                    self.draw_tape(&mut frame, card);
                    let (commit, discard) = (
                        Point::new(card.x + card.width - 46.0, card.y + card.height / 2.0),
                        Point::new(card.x + card.width - 22.0, card.y + card.height / 2.0),
                    );
                    frame.fill(
                        &Path::circle(discard, 11.0),
                        Color::from_rgba(1.0, 1.0, 1.0, 0.06),
                    );
                    frame.fill(&Path::circle(commit, 11.0), MINT_DEEP);
                    self.draw_cross(&mut frame, discard, RED);
                    self.draw_check(&mut frame, commit, MINT_LIGHT);
                }
            }
            Shape::Notice => {
                let (text, bad) = self
                    .notice
                    .clone()
                    .unwrap_or_else(|| (self.status.clone(), self.status_bad));
                let dot = if bad { RED } else { MINT };
                let scale = text_scale();
                let size = 11.5 * scale;
                let line_h = 14.0 * scale;
                // Characters that fit the card's width at this text size, so
                // larger text wraps sooner rather than running past the rim.
                let per_line = ((card.width - 40.0) / (size * 0.56)).max(8.0) as usize;
                let lines = wrap(&text, per_line, 3);
                // Centre the block in the card and put the dot on its first
                // line, so one line and three both sit level.
                let block = lines.len().max(1) as f32 * line_h;
                let top = card.y + (card.height - block) / 2.0 + line_h / 2.0;
                frame.fill(&Path::circle(Point::new(card.x + 16.0, top), 2.6), dot);
                for (index, line) in lines.iter().enumerate() {
                    frame.fill_text(Text {
                        content: line.clone(),
                        position: Point::new(card.x + 26.0, top + index as f32 * line_h),
                        color: if bad { RED } else { INK },
                        size: size.into(),
                        font: Font::default(),
                        horizontal_alignment: alignment::Horizontal::Left,
                        vertical_alignment: Alignment::Center.into(),
                        ..Text::default()
                    });
                }
                let _ = self.ready;
            }
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Self::State,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        match cursor.position_in(bounds) {
            Some(position) => match self.hit_test(position) {
                Some(_) => mouse::Interaction::Pointer,
                None => mouse::Interaction::default(),
            },
            None => mouse::Interaction::default(),
        }
    }
}

impl PillCanvas {
    fn hit_test(&self, point: Point) -> Option<()> {
        let centre = self.card.center();
        match self.shape {
            Shape::Hover => {
                let out = 34.0 * self.expand;
                for offset in [-out, 0.0, out] {
                    let at = Point::new(centre.x + offset, centre.y);
                    if (point.x - at.x).abs() <= 15.0 && (point.y - at.y).abs() <= 17.0 {
                        return Some(());
                    }
                }
                None
            }
            Shape::Live if self.collapse < 0.5 => {
                let commit = Point::new(self.card.x + self.card.width - 46.0, centre.y);
                let discard = Point::new(self.card.x + self.card.width - 22.0, centre.y);
                if (point.x - commit.x).hypot(point.y - commit.y) <= 13.0
                    || (point.x - discard.x).hypot(point.y - discard.y) <= 13.0
                {
                    return Some(());
                }
                None
            }
            _ => None,
        }
    }

    fn draw_mic(&self, frame: &mut Frame, centre: Point, scale: f32, ink: Color) {
        let top = centre.y - 4.0 * scale;
        let body = Path::rounded_rectangle(
            Point::new(centre.x - 3.0 * scale, top),
            Size::new(6.0 * scale, 9.0 * scale),
            (3.0 * scale).into(),
        );
        frame.fill(&body, ink);
        // The cradle: two short shoulders either side of the capsule, and the
        // stem below, which is how a mic glyph reads at this size.
        for side in [-1.0f32, 1.0] {
            frame.stroke(
                &Path::line(
                    Point::new(centre.x + side * 5.0 * scale, centre.y - 1.0 * scale),
                    Point::new(centre.x + side * 5.0 * scale, centre.y + 2.0 * scale),
                ),
                Stroke::default().with_color(ink).with_width(1.2),
            );
        }
        frame.stroke(
            &Path::line(
                Point::new(centre.x - 5.0 * scale, centre.y + 2.0 * scale),
                Point::new(centre.x + 5.0 * scale, centre.y + 2.0 * scale),
            ),
            Stroke::default().with_color(ink).with_width(1.2),
        );
        frame.fill_rectangle(
            Point::new(centre.x - 0.6, centre.y + 7.0 * scale),
            Size::new(1.2, 2.5 * scale),
            ink,
        );
    }

    fn draw_stop(&self, frame: &mut Frame, centre: Point, ink: Color) {
        frame.fill(
            &Path::rounded_rectangle(
                Point::new(centre.x - 3.5, centre.y - 3.5),
                Size::new(7.0, 7.0),
                1.5.into(),
            ),
            ink,
        );
    }

    fn draw_clock(&self, frame: &mut Frame, centre: Point, ink: Color) {
        frame.stroke(
            &Path::circle(centre, 6.0),
            Stroke::default().with_color(ink).with_width(1.3),
        );
        frame.stroke(
            &Path::line(centre, Point::new(centre.x, centre.y - 2.6)),
            Stroke::default().with_color(ink).with_width(1.2),
        );
        frame.stroke(
            &Path::line(centre, Point::new(centre.x + 2.2, centre.y + 1.2)),
            Stroke::default().with_color(ink).with_width(1.2),
        );
    }

    fn draw_sliders(&self, frame: &mut Frame, centre: Point, ink: Color) {
        for (index, knob) in [(-3.0f32), (2.0), (-1.0)].iter().enumerate() {
            let y = centre.y - 4.0 + index as f32 * 4.0;
            frame.stroke(
                &Path::line(Point::new(centre.x - 5.0, y), Point::new(centre.x + 5.0, y)),
                Stroke::default().with_color(ink).with_width(1.1),
            );
            frame.fill(
                &Path::circle(Point::new(centre.x + knob * 0.8, y), 1.5),
                ink,
            );
        }
    }

    fn draw_check(&self, frame: &mut Frame, centre: Point, ink: Color) {
        frame.stroke(
            &Path::new(|builder| {
                builder.move_to(Point::new(centre.x - 3.4, centre.y));
                builder.line_to(Point::new(centre.x - 1.0, centre.y + 2.6));
                builder.line_to(Point::new(centre.x + 3.6, centre.y - 2.8));
            }),
            Stroke::default().with_color(ink).with_width(1.7),
        );
    }

    fn draw_cross(&self, frame: &mut Frame, centre: Point, ink: Color) {
        let stroke = Stroke::default().with_color(ink).with_width(1.7);
        frame.stroke(
            &Path::line(
                Point::new(centre.x - 3.0, centre.y - 3.0),
                Point::new(centre.x + 3.0, centre.y + 3.0),
            ),
            stroke,
        );
        frame.stroke(
            &Path::line(
                Point::new(centre.x + 3.0, centre.y - 3.0),
                Point::new(centre.x - 3.0, centre.y + 3.0),
            ),
            stroke,
        );
    }

    fn draw_tape(&self, frame: &mut Frame, card: Rectangle) {
        let tape_x = card.x + 26.0;
        let mid = card.y + card.height / 2.0;
        // The dot that says the microphone is open.
        frame.fill(
            &Path::circle(Point::new(card.x + 16.0, mid), wave::DOT / 2.0),
            MINT,
        );
        let scroll = wave::scroll_offset(self.slice, self.idle);
        let contour = wave::contour_of(&self.tape);
        for (index, peak) in contour.iter().enumerate() {
            let x = tape_x + index as f32 * wave::PITCH - scroll;
            if x < tape_x - wave::PITCH || x > tape_x + wave::VIEW {
                continue;
            }
            let fade = 1.0 - (index as f32 / wave::COLUMNS as f32);
            let rest = self.idle.clamp(0.0, 1.0);
            let position = index as f32 / wave::COLUMNS as f32;
            let lift = wave::arc_lift(position, self.pulse, self.collapse > 0.01);
            let live_level = wave::tape_level(&self.tape, index);
            let level = live_level * (1.0 - rest) + wave::arc_at(position) * lift * rest;
            let (height, top, _) = wave::bar_edges(level);
            let slice = self.tape[index];
            let colour = mix(MINT_DEEP, MINT_LIGHT, slice.pitch.clamp(0.0, 1.0));
            let alpha = 0.35 + 0.65 * fade;
            frame.fill_rectangle(
                Point::new(x, mid - height / 2.0),
                Size::new(wave::BAR, height),
                with_alpha(colour, alpha),
            );
            // The contour mark: a short line above a peak, so a falling bar
            // leaves its peak behind rather than holding a bar in place.
            if *peak > live_level + 0.02 {
                let cap = wave::cap_top(*peak, true);
                frame.fill_rectangle(
                    Point::new(x, mid - wave::COLUMN / 2.0 + cap),
                    Size::new(wave::BAR, wave::CAP_HEIGHT),
                    with_alpha(MINT_LIGHT, alpha * 0.5),
                );
            }
            let _ = top;
        }
    }

    /// The tape folded into the loading ring: the same columns, on a circle,
    /// with one head of light orbiting them.
    fn draw_ring(&self, frame: &mut Frame, card: Rectangle) {
        let centre = Point::new(card.x + card.width / 2.0 - 40.0, card.y + card.height / 2.0);
        let phase = self.pulse * wave::RING_SPIN;
        for index in 0..wave::COLUMNS {
            let angle = index as f32 / wave::COLUMNS as f32 * std::f32::consts::TAU + phase * 0.5;
            let head = (index as f32 / wave::COLUMNS as f32
                - (phase % std::f32::consts::TAU) / std::f32::consts::TAU
                + 1.0)
                % 1.0;
            let light = if head < wave::RING_HEAD {
                1.0 - head / wave::RING_HEAD
            } else {
                0.0
            };
            let at = Point::new(
                centre.x + wave::RING_RADIUS * angle.cos(),
                centre.y + wave::RING_RADIUS * angle.sin(),
            );
            frame.fill(
                &Path::circle(at, wave::RING_DOT),
                with_alpha(MINT, 0.35 + 0.65 * light),
            );
        }
        // The words are elsewhere; the pill says so rather than showing a
        // waveform that would be a lie.
        frame.fill_text(Text {
            content: "polishing…".to_string(),
            position: Point::new(card.x + card.width - 66.0, card.y + card.height / 2.0),
            color: INK_3,
            size: 11.0.into(),
            font: Font::default(),
            horizontal_alignment: alignment::Horizontal::Right,
            vertical_alignment: Alignment::Center.into(),
            ..Text::default()
        });
    }
}

fn with_alpha(color: Color, alpha: f32) -> Color {
    Color {
        a: color.a * alpha.clamp(0.0, 1.0),
        ..color
    }
}

fn mix(from: Color, to: Color, amount: f32) -> Color {
    let t = amount.clamp(0.0, 1.0);
    Color {
        r: from.r + (to.r - from.r) * t,
        g: from.g + (to.g - from.g) * t,
        b: from.b + (to.b - from.b) * t,
        a: from.a + (to.a - from.a) * t,
    }
}

/// Wrap a notice into at most `lines` lines of roughly `width` characters, so a
/// long refusal sentence is not truncated mid-word.
fn wrap(text: &str, width: usize, lines: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.chars().count() + word.chars().count() + 1 > width && !current.is_empty() {
            out.push(std::mem::take(&mut current));
            if out.len() == lines {
                break;
            }
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if out.len() < lines && !current.is_empty() {
        out.push(current);
    }
    out
}

/// The notice card's size: its width hugs the longest wrapped line, so a short
/// notice is a small pill and a long sentence grows the card. Both axes follow
/// the system text size, so large type widens and heightens the pill instead of
/// squeezing the sentence into the fixed capsule.
fn notice_size(text: &str) -> (f32, f32) {
    let scale = text_scale();
    let size = 11.5 * scale;
    let per_line = ((NOTICE.0 * scale - 40.0) / (size * 0.56)).max(8.0) as usize;
    let lines = wrap(text, per_line, 3);
    let longest = lines
        .iter()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(0) as f32;
    // 0.50em is the tighter average glyph width: the wrap above still uses
    // 0.56 so the text cannot outgrow a card measured at 0.50.
    let width = (longest * size * 0.50 + 38.0).clamp(132.0 * scale, NOTICE.0 * scale);
    let height = (lines.len().max(1) as f32 * 14.0 + 22.0) * scale;
    (width, height.max(NOTICE.1 * scale))
}
