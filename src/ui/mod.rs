//! Wisper, drawn by the GPU.
//!
//! One blurred card in two sizes: a 440×96 pill at rest, a 440×498 panel for
//! transcript / history / settings. The pill and the panel are two rounded
//! rects separated by a 10pt seam so the seam shows blurred desktop, never a
//! second surface. Selection and hover are instant; the panel fades in over
//! 180ms and the native window eases between its two heights.
//!
//! The view never calls the desktop and never sees its token. Insertion runs
//! here because the keystroke belongs to the focused app, but only for a
//! committed final plus an explicit key press — interim text is display only.

pub mod icons;

use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    div, linear_color_stop, linear_gradient, px, rgba, AnyWindowHandle, Context, FocusHandle,
    IntoElement, KeyDownEvent, Render, SharedString, Styled, Window,
};

use crate::core::clipboard::{preview as clip_preview, ClipboardHistory};
use crate::core::dictation::{history_text, DictationHandle, DictationManager, TurnPhase};
use crate::core::history::History;
use crate::core::{DictationEvent, EventSink, LevelFrame, SessionState, UiEvent};

pub const WIDTH: f32 = 440.;
pub const PILL_HEIGHT: f32 = 96.;
pub const PANEL_HEIGHT: f32 = 392.;
pub const TOTAL_HEIGHT: f32 = 498.;
pub const GAP: f32 = 10.;
pub const RADIUS: f32 = 48.;

const INK: u32 = 0xf1f2f7;
const INK_2: u32 = 0xb7bac4;
const INK_3: u32 = 0x858994;
const MINT: u32 = 0x8fe3c6;
const RED: u32 = 0xff9a9a;

fn card() -> gpui::Background {
    linear_gradient(
        180.,
        linear_color_stop(rgba(0x050508f0), 0.),
        linear_color_stop(rgba(0x1c1c23f2), 1.),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum View {
    #[default]
    Pill,
    Transcript,
    History,
    Settings,
}

pub struct Core {
    pub dictation: Arc<DictationManager>,
    pub handle: DictationHandle,
    pub store: std::path::PathBuf,
}

pub struct WisperApp {
    pub focus: FocusHandle,
    core: Core,
    sink: EventSink,
    hotkey_label: String,
    hotkey_detail: String,
    hotkey_registered: bool,
    status: String,
    status_bad: bool,
    interim: String,
    polished: String,
    pasted: bool,
    fallback: bool,
    history_offset: usize,
    clip_rows: Vec<String>,
    last_app: String,
    levels: [f32; 5],
    rms: f32,
    is_speaking: bool,
    phase: String,
    view: View,
    history: Vec<crate::core::history::HistoryRow>,
    toast: Option<(String, std::time::Instant)>,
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
        let history = History::new(&core.store).rows;
        let clip_rows = ClipboardHistory::new(&core.store).rows().to_vec();
        // The two sizes are one rule: pill + seam + panel. Fail here, not on screen.
        debug_assert!((PILL_HEIGHT + GAP + PANEL_HEIGHT - TOTAL_HEIGHT).abs() < 0.01);
        Self {
            focus: cx.focus_handle(),
            core,
            sink,
            hotkey_label: label,
            hotkey_detail: detail,
            hotkey_registered: registered,
            status: "Waiting for Meliora…".to_string(),
            status_bad: false,
            interim: String::new(),
            polished: String::new(),
            pasted: false,
            fallback: false,
            history_offset: 0,
            clip_rows,
            last_app: String::new(),
            levels: [0.0; 5],
            rms: 0.0,
            is_speaking: false,
            phase: "listen".to_string(),
            view: View::Pill,
            history,
            toast: None,
        }
    }

    pub fn attach_window(&mut self, _window: AnyWindowHandle) {}

    /// Summoned: open the mic on the desktop and show the transcript panel.
    /// Summoning mid-turn cancels it instead of stacking a second one — a
    /// tray click has no release edge, so the toggle is the stop.
    pub fn summon(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        match self.core.dictation.phase() {
            TurnPhase::Listening | TurnPhase::Polishing => {
                self.core.handle.cancel();
            }
            _ => {
                self.core.handle.start();
                self.view = View::Transcript;
            }
        }
        cx.notify();
    }

    /// Hotkey released: close the mic. The committed line arrives on the
    /// socket, the pump hands it to the turn manager, and the polished text
    /// pastes itself into the focused app.
    pub fn release(&mut self, cx: &mut Context<Self>) {
        self.core.dictation.stop();
        cx.notify();
    }

    pub fn open_settings_public(&mut self, cx: &mut Context<Self>) {
        self.view = View::Settings;
        cx.notify();
    }

    pub fn open_history_public(&mut self, cx: &mut Context<Self>) {
        self.reload_lists();
        self.view = View::History;
        cx.notify();
    }

    pub fn clear_history(&mut self, cx: &mut Context<Self>) {
        let mut history = History::new(&self.core.store);
        history.clear();
        self.history = history.rows;
        let mut clips = ClipboardHistory::new(&self.core.store);
        clips.clear();
        self.clip_rows.clear();
        self.history_offset = 0;
        self.toast = Some(("History cleared".to_string(), std::time::Instant::now()));
        cx.notify();
    }

    fn reload_lists(&mut self) {
        self.history = History::new(&self.core.store).rows;
        self.clip_rows = ClipboardHistory::new(&self.core.store).rows().to_vec();
        self.history_offset = self
            .history_offset
            .min(self.history.len().saturating_sub(1));
    }

    /// Paste the staged polish into the focused app, on a worker thread so
    /// the clipboard dance and the paste keystroke never hitch the GPU frame.
    /// Only a committed final pastes; interim text is display only, always.
    /// A turn pastes once: after `Pasted`, Enter is a no-op, not a duplicate.
    fn paste_current(&mut self, cx: &mut Context<Self>) {
        if self.polished.trim().is_empty() {
            self.toast = Some((
                "Nothing staged yet — dictate first".to_string(),
                std::time::Instant::now(),
            ));
            cx.notify();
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
        std::thread::spawn(move || match crate::host::insert_text(&text) {
            Ok(displaced) => {
                let mut history = History::new(&store);
                history.push(history_text(&interim, &text), app);
                ClipboardHistory::record(&store, displaced, &text);
                sink(UiEvent::Dictation(DictationEvent::Pasted { text }));
            }
            Err(message) => sink(UiEvent::Dictation(DictationEvent::Failed { message })),
        });
        cx.notify();
    }

    /// Copy a clipboard-history row again (History panel, keys `1`–`5`).
    /// Copy-only, on purpose: the panel holds the focus, so a keystroke
    /// would land in Wisper itself. The row goes on the clipboard and the
    /// user pastes it where they like. This is not a dictation: it never
    /// touches the turn machine or the dictation history.
    fn recopy_clipboard(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(text) = self.clip_rows.get(index).cloned() else {
            return;
        };
        let store = self.core.store.clone();
        let sink = self.sink.clone();
        std::thread::spawn(move || {
            let displaced = crate::host::peek_clipboard();
            match crate::host::copy_text(&text) {
                Ok(()) => {
                    ClipboardHistory::record(&store, displaced, &text);
                    sink(UiEvent::Dictation(DictationEvent::Copied { text }));
                }
                Err(message) => sink(UiEvent::Dictation(DictationEvent::Failed { message })),
            }
        });
        cx.notify();
    }

    fn cancel_turn(&mut self, cx: &mut Context<Self>) {
        self.core.handle.cancel();
        self.view = View::Pill;
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // The tray menu owns the same verbs; the keyboard is the fast path.
        if event.keystroke.modifiers.platform {
            match event.keystroke.key.as_str() {
                "," => self.open_settings_public(cx),
                "h" => self.open_history_public(cx),
                "q" => (self.sink)(UiEvent::Shell(crate::core::ShellEvent::Quit)),
                _ => {}
            }
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.cancel_turn(cx),
            "enter" => self.paste_current(cx),
            "up" if self.view == View::History => {
                self.history_offset = self.history_offset.saturating_sub(1);
                cx.notify();
            }
            "down" if self.view == View::History => {
                let max = self.history.len().saturating_sub(1);
                self.history_offset = (self.history_offset + 1).min(max);
                cx.notify();
            }
            key if self.view == View::History && ("1"..="5").contains(&key) => {
                let index: usize = key.parse().unwrap_or(1);
                self.recopy_clipboard(index - 1, cx);
            }
            _ => {}
        }
    }

    pub fn on_event(&mut self, event: UiEvent, cx: &mut Context<Self>) {
        match event {
            UiEvent::Session(state) => match state {
                SessionState::Waiting => {
                    self.status = "Waiting for Meliora…".to_string();
                    self.status_bad = false;
                }
                SessionState::Ready { .. } => {
                    self.status = "Ready — hold hotkey and speak".to_string();
                    self.status_bad = false;
                }
                SessionState::HealthOnly { error, reason } => {
                    self.status = if error.is_empty() {
                        format!("Dictation closed ({reason})")
                    } else {
                        error
                    };
                    self.status_bad = true;
                }
                SessionState::Refused { message, .. } => {
                    self.status = message;
                    self.status_bad = true;
                }
            },
            UiEvent::Levels(frame) => {
                let LevelFrame {
                    rms,
                    bands,
                    phase,
                    is_speaking,
                } = frame;
                self.levels = bands;
                self.rms = rms;
                // The level frame carries the desktop's own phase verdict —
                // same source as `assistantPhase`, so both drive one line.
                self.phase = phase;
                self.is_speaking = is_speaking;
            }
            UiEvent::Interim(text) => {
                self.interim = text;
                self.view = View::Transcript;
            }
            UiEvent::Dictation(DictationEvent::Listening) => {
                self.interim.clear();
                self.polished.clear();
                self.view = View::Transcript;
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
                // The release was the gesture: the polished text goes into
                // the focused app on its own. Enter only retries a paste
                // that failed.
                self.paste_current(cx);
                return;
            }
            UiEvent::Dictation(DictationEvent::Copied { text }) => {
                self.reload_lists();
                self.toast = Some((
                    format!("Copied “{}” — paste it where you like", clip_preview(&text)),
                    std::time::Instant::now(),
                ));
            }
            UiEvent::Dictation(DictationEvent::Pasted { text }) => {
                self.polished = text;
                self.last_app.clear();
                self.reload_lists();
                self.view = View::Pill;
                // A fallback insert is still the user's own words — but the
                // pill must not claim the Brain cleaned them.
                let mark = if self.fallback {
                    "Pasted (basic cleanup — Brain unreachable)"
                } else {
                    "Pasted ✓"
                };
                self.toast = Some((mark.to_string(), std::time::Instant::now()));
            }
            UiEvent::Dictation(DictationEvent::Cancelled) => {
                self.view = View::Pill;
            }
            UiEvent::Dictation(DictationEvent::Failed { message }) => {
                self.status = message;
                self.status_bad = true;
                // A failed paste may be retried with Enter; a failed start
                // or polish leaves nothing staged, so Enter stays a no-op.
                self.pasted = false;
            }
            UiEvent::Phase(phase) => {
                self.phase = phase;
            }
            UiEvent::Shell(crate::core::ShellEvent::ShowSettings) => {
                self.view = View::Settings;
            }
            UiEvent::Shell(crate::core::ShellEvent::ShowHistory) => {
                self.reload_lists();
                self.view = View::History;
            }
            UiEvent::Shell(crate::core::ShellEvent::ClearHistory) => {
                self.clear_history(cx);
                return;
            }
            _ => {}
        }
        cx.notify();
    }
}

fn showing_toast(toast: &Option<(String, std::time::Instant)>) -> Option<String> {
    toast.as_ref().and_then(|(text, at)| {
        if at.elapsed() < std::time::Duration::from_millis(2500) {
            Some(text.clone())
        } else {
            None
        }
    })
}

impl Render for WisperApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let turn = self.core.dictation.phase();
        let turn_text = match turn {
            TurnPhase::Idle => "idle",
            TurnPhase::Listening => "listening",
            TurnPhase::Polishing => "polishing",
            TurnPhase::Done => "done",
        };
        let dot = if self.is_speaking { MINT } else { INK_3 };
        let main_text = if self.polished.is_empty() {
            if self.interim.is_empty() {
                SharedString::from("Hold the hotkey and speak — release to polish + paste")
            } else {
                SharedString::from(self.interim.clone())
            }
        } else {
            SharedString::from(self.polished.clone())
        };
        let status_color = if self.status_bad { RED } else { INK_3 };

        let mut panel = div().flex().flex_col().gap(px(8.));
        match self.view {
            View::History => {
                panel = panel.child(div().text_size(px(13.)).text_color(gpui::rgb(INK)).child(
                    SharedString::from(format!("History — {} pastes", self.history.len())),
                ));
                // Eight rows fit the 392pt panel; ↑/↓ pages the rest.
                // Nothing is reachable only by scrolling without a key.
                let shown = self
                    .history_offset
                    .min(self.history.len().saturating_sub(1));
                self.history_offset = shown;
                for row in self.history.iter().skip(shown).take(8) {
                    panel =
                        panel.child(div().text_size(px(11.)).text_color(gpui::rgb(INK_2)).child(
                            SharedString::from(format!("{} · {} — {}", row.at, row.app, row.text)),
                        ));
                }
                if !self.clip_rows.is_empty() {
                    panel =
                        panel.child(div().text_size(px(11.)).text_color(gpui::rgb(INK_3)).child(
                            SharedString::from("Clipboard — press 1–5 to copy again".to_string()),
                        ));
                    for (index, row) in self.clip_rows.iter().take(5).enumerate() {
                        panel = panel.child(
                            div().text_size(px(11.)).text_color(gpui::rgb(INK_2)).child(
                                SharedString::from(format!("{}  {}", index + 1, clip_preview(row))),
                            ),
                        );
                    }
                }
            }
            View::Settings => {
                panel = panel
                    .child(
                        div().text_size(px(13.)).text_color(gpui::rgb(INK)).child(SharedString::from(
                            format!(
                                "Settings — hotkey {} ({})",
                                self.hotkey_label,
                                if self.hotkey_registered { "live" } else { "refused" }
                            ),
                        )),
                    )
                    .child(
                        div().text_size(px(11.)).text_color(gpui::rgb(INK_2)).child(SharedString::from(
                            self.hotkey_detail.clone(),
                        )),
                    )
                    .child(
                        div().text_size(px(11.)).text_color(gpui::rgb(INK_2)).child(SharedString::from(
                            "Dictionary and styles live beside history.json — edit them while Wisper is closed.".to_string(),
                        )),
                    );
            }
            _ => {
                panel =
                    panel
                        .child(
                            div()
                                .text_size(px(20.))
                                .text_color(gpui::rgb(INK))
                                .child(main_text),
                        )
                        .child(div().flex().flex_row().gap(px(4.)).children(
                            self.levels.iter().map(|level| {
                                let height = 4.0 + level.clamp(0.0, 1.0) * 22.0;
                                div()
                                    .w(px(5.))
                                    .h(px(height))
                                    .rounded(px(3.))
                                    .bg(gpui::rgb(MINT))
                            }),
                        ));
            }
        }
        if let Some(toast) = showing_toast(&self.toast) {
            panel = panel.child(
                div()
                    .text_size(px(11.))
                    .text_color(gpui::rgb(MINT))
                    .child(SharedString::from(toast)),
            );
        }

        div()
            .w(px(WIDTH))
            .h(px(if self.view == View::Pill {
                PILL_HEIGHT
            } else {
                TOTAL_HEIGHT
            }))
            .rounded(px(RADIUS))
            .bg(card())
            .border_1()
            .border_color(rgba(0xffffff13))
            .p(px(24.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .w(px(14.))
                            .h(px(14.))
                            .rounded_full()
                            .bg(gpui::rgb(dot)),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(gpui::rgb(INK_2))
                            .child(SharedString::from(format!(
                                "{} · {} · rms {:.2}",
                                self.phase, turn_text, self.rms
                            ))),
                    ),
            )
            .child(panel)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_between()
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(INK_2))
                    .child(SharedString::from(self.status.clone()))
                    .child(SharedString::from(self.hotkey_label.clone())),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(status_color))
                    .child(SharedString::from(self.hotkey_detail.clone())),
            )
    }
}
