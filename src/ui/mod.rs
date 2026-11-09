//! MelioraWisper's pill, drawn by the GPU.
//!
//! The pill is a notch, not a panel. At rest it is a 112 × 28 capsule with one
//! mic glyph — the size of a menu-bar notch. Hovering anywhere in its window
//! opens it to 248 × 36 and reveals the three options (dictate, history,
//! settings), and hovering an option names it. Dictating opens it to
//! 288 × 52 with a live waveform and two round buttons: ✓ commits (paste into
//! the focused field, keep the text on the clipboard), ✕ discards.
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
    Bounds, Context, FocusHandle, IntoElement, KeyDownEvent, Render, SharedString, Styled, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions,
};

use crate::core::clipboard::ClipboardHistory;
use crate::core::dictation::{history_text, DictationManager, TurnPhase};
use crate::core::history::History;
use crate::core::{DictationEvent, EventSink, LevelFrame, MicState, SessionState, UiEvent};
use crate::ui::glyph::Glyphs;
use crate::ui::icons::Tint;
use crate::ui::menu::TrayMenu;
use crate::ui::settings::{SettingsApp, Tab};

/// At rest: a notch. Hover: the options. Live: waveform plus ✓ and ✕.
pub const REST: (f32, f32) = (112., 28.);
pub const HOVER: (f32, f32) = (248., 36.);
pub const LIVE: (f32, f32) = (288., 52.);
/// A notice gets three lines: the desktop's refusal sentences are long, and a
/// notch that truncates them mid-word is not an honest status.
pub const NOTICE: (f32, f32) = (288., 60.);

/// The frame the window is opened at: the widest card plus a margin. The card
/// shrinks inside it, bottom-centred, so no native edge moves on hover. The
/// margin is transparent and turned click-through, so it cannot swallow a click
/// meant for the app beside the pill.
pub const WINDOW_W: f32 = 300.;
pub const WINDOW_H: f32 = 64.;

/// How far above the display's bottom edge the pill floats. A docked pill is
/// drawn behind the Dock's own window (the Dock sits at a higher window
/// level), so the notch has to clear a full Dock plus its magnification.
pub const CLEARANCE: f32 = 128.;

/// The waveform with no audio behind it: a still arc, tallest in the middle.
const RESTING: [f32; 9] = [6., 10., 15., 19., 21., 19., 15., 10., 6.];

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
    hotkey_detail: String,
    hotkey_registered: bool,
    status: String,
    status_bad: bool,
    session_ready: bool,
    mic_state: MicState,
    interim: String,
    polished: String,
    pasted: bool,
    fallback: bool,
    last_app: String,
    levels: [f32; 5],
    rms: f32,
    is_speaking: bool,
    hands_free: bool,
    hovering: bool,
    watching: bool,
    click_through: bool,
    hover_icon: Option<Feature>,
    notice: Option<Notice>,
    settings: Option<AnyWindowHandle>,
    menu: Option<AnyWindowHandle>,
}

impl WisperApp {
    pub fn new(
        core: Core,
        sink: EventSink,
        label: String,
        registered: bool,
        detail: String,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus: cx.focus_handle(),
            core,
            sink,
            glyphs: Glyphs::new(),
            hotkey_label: label,
            hotkey_detail: detail,
            hotkey_registered: registered,
            status: "Waiting for Meliora…".to_string(),
            status_bad: false,
            session_ready: false,
            mic_state: MicState::Unknown,
            interim: String::new(),
            polished: String::new(),
            pasted: false,
            fallback: false,
            last_app: String::new(),
            levels: [0.0; 5],
            rms: 0.0,
            is_speaking: false,
            hands_free: false,
            hovering: false,
            watching: false,
            click_through: false,
            hover_icon: None,
            notice: None,
            settings: None,
            menu: None,
        }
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

    /// The frontmost app, recorded when a turn starts — off the UI thread,
    /// because the lookup shells out to the OS. Without it a click on the
    /// pill would name Wisper itself as the paste target.
    fn record_target(&self) {
        let manager = self.core.dictation.clone();
        std::thread::spawn(move || manager.set_target(crate::host::frontmost_app()));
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
            is_resizable: false,
            is_minimizable: false,
            is_movable: true,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let store = self.core.store.clone();
        let label = self.hotkey_label.clone();
        let detail = self.hotkey_detail.clone();
        let registered = self.hotkey_registered;
        let status = self.status.clone();
        let status_bad = self.status_bad;
        let sink = self.sink.clone();
        let opened = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| {
                SettingsApp::new(
                    store, label, detail, registered, status, status_bad, tab, sink, cx,
                )
            });
            window.focus(&view.read(cx).focus);
            view
        });
        if let Ok(handle) = opened {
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
        std::thread::spawn(move || {
            // A click on ✓ moved focus to the pill; give the target its focus
            // back before the keystroke, or the paste lands in our own window.
            crate::host::activate_app(&app);
            std::thread::sleep(Duration::from_millis(90));
            match crate::host::insert_text(&text) {
                Ok(displaced) => {
                    let mut history = History::new(&store);
                    history.push(history_text(&interim, &text), app);
                    ClipboardHistory::record(&store, displaced, &text);
                    sink(UiEvent::Dictation(DictationEvent::Pasted { text }));
                }
                Err(message) => sink(UiEvent::Dictation(DictationEvent::Failed { message })),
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
            UiEvent::Mic(state) => {
                // A refusal is worth one sentence, once: the desktop has already
                // asked the OS on its first check, and repeating it every poll
                // would be a pill that nags.
                let denied_now = state == MicState::Denied && self.mic_state != MicState::Denied;
                self.mic_state = state;
                if denied_now {
                    self.set_notice("Allow Meliora the microphone", true, cx);
                }
            }
            UiEvent::Levels(frame) => {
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
            }) => {
                self.interim = raw;
                self.polished = polished;
                self.last_app = app;
                self.pasted = false;
                self.fallback = fallback;
                // Release (or ✓) was the gesture: the polished text goes into
                // the focused app on its own. Enter only retries a failure.
                self.paste_current(cx);
                return;
            }
            UiEvent::Dictation(DictationEvent::Pasted { text }) => {
                self.polished = text;
                self.last_app.clear();
                self.hands_free = false;
                let mark = if self.fallback {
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

    fn rest_card(&self) -> AnyElement {
        div()
            .w_full()
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .child(self.glyphs.img(
                "mic",
                if self.session_ready {
                    Tint::Ink2
                } else {
                    Tint::Ink3
                },
                13.,
            ))
            .into_any_element()
    }

    fn hover_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let label = match self.hover_icon {
            Some(Feature::Dictate) => format!("Dictate · {}", self.hotkey_label),
            Some(Feature::History) => "History".to_string(),
            Some(Feature::Settings) => "Settings".to_string(),
            None => self.hotkey_label.clone(),
        };
        div()
            .w_full()
            .h_full()
            .px(px(6.))
            .flex()
            .items_center()
            .gap(px(2.))
            .child(self.feature_button(Feature::Dictate, cx))
            .child(self.feature_button(Feature::History, cx))
            .child(self.feature_button(Feature::Settings, cx))
            .child(div().flex_1())
            .child(
                div()
                    .pr(px(8.))
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(if self.status_bad { RED } else { INK_3 }))
                    .truncate()
                    .child(SharedString::from(label)),
            )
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

    /// Nine bars, level-shaped, mint. With no meter frames yet — the desktop is
    /// still opening the mic, or its gate is closed — a resting arc keeps the
    /// pill reading as a waveform instead of a row of dots, and the first real
    /// level replaces it. While polishing the wave settles into a flat, dim
    /// row: the mic is closed and the pill says so.
    fn waveform(&self, polishing: bool) -> AnyElement {
        let silent = self.rms <= 0.001 && self.levels.iter().all(|level| *level <= 0.001);
        let bars: Vec<AnyElement> = (0..9)
            .map(|index| {
                let level = self.levels[index % 5].clamp(0.0, 1.0);
                let height = if polishing {
                    5.0 + (index % 3) as f32
                } else if silent {
                    RESTING[index]
                } else {
                    3.0 + level * 19.0 * (0.65 + 0.35 * self.rms.clamp(0.0, 1.0))
                };
                let alpha = if polishing { 0x59 } else { 0xcc };
                div()
                    .w(px(3.))
                    .h(px(height))
                    .rounded(px(1.5))
                    .bg(rgba((MINT << 8) | alpha))
                    .into_any_element()
            })
            .collect();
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

    fn feature_button(&self, feature: Feature, cx: &mut Context<Self>) -> AnyElement {
        let active = self.hover_icon == Some(feature);
        div()
            .id(feature.id())
            .w(px(28.))
            .h(px(28.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(active, |el| el.bg(rgba(0xffffff1c)))
            .child(self.glyphs.img(
                feature.glyph(),
                if active { Tint::Ink } else { Tint::Ink2 },
                15.,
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
        let (width, height) = self.card_size();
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
                let updated = this.update_in(cx, |this, window, cx| {
                    let (width, height) = this.card_size();
                    let inside = crate::host::pointer_over_card(window, width, height);
                    if this.click_through == inside {
                        this.click_through = !inside;
                        crate::host::set_click_through(window, !inside);
                    }
                    this.hover(inside, cx);
                });
                if updated.is_err() {
                    break;
                }
            })
            .detach();
        }
        let content: AnyElement = match self.shape() {
            Shape::Rest => self.rest_card(),
            Shape::Hover => self.hover_card(cx),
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
                    .w(px(width))
                    .h(px(height))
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
    fn the_capsule_never_looks_like_a_panel() {
        assert!(LIVE.1 <= 56.0);
        assert!(LIVE.0 <= 288.0);
    }

    #[test]
    fn a_notice_is_one_short_line() {
        assert_eq!(short("Pasted ✓"), "Pasted ✓");
        let long = "x".repeat(120);
        assert!(short(&long).chars().count() <= 28);
        assert!(short("a\n b\tc").contains(' '));
    }
}
