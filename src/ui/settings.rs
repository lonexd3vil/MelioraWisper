//! Settings and history, in their own window.
//!
//! The pill never grows into a panel: this is a separate normal window with
//! two tabs, and closing it leaves the pill exactly as it was. Everything it
//! shows is read from the same `0600` files in the store, so a value here and
//! a value on disk can never disagree for long.

use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    div, linear_color_stop, linear_gradient, px, rgba, AnyElement, Context, FocusHandle,
    IntoElement, KeyDownEvent, Render, SharedString, Styled, Window,
};

use crate::core::clipboard::{preview as clip_preview, ClipboardHistory};
use crate::core::history::History;
use crate::core::models::{read_stt_model, write_stt_model, SttModel};
use crate::core::{DictationEvent, EventSink, ShellEvent, UiEvent};
use crate::ui::glyph::Glyphs;
use crate::ui::icons::Tint;

pub const WIDTH: f32 = 560.;
pub const HEIGHT: f32 = 620.;

const INK: u32 = 0xf1f2f7;
const INK_2: u32 = 0xb7bac4;
const INK_3: u32 = 0x858994;
const MINT: u32 = 0x8fe3c6;
const RED: u32 = 0xff9a9a;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    General,
    History,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::History => "History",
        }
    }
}

fn card() -> gpui::Background {
    linear_gradient(
        180.,
        linear_color_stop(rgba(0x0c0c11fa), 0.),
        linear_color_stop(rgba(0x15151bfa), 1.),
    )
}

struct Notice {
    text: String,
}

pub struct SettingsApp {
    pub focus: FocusHandle,
    tab: Tab,
    store: std::path::PathBuf,
    hotkey_label: String,
    hotkey_detail: String,
    registered: bool,
    status: String,
    status_bad: bool,
    stt_models: Vec<SttModel>,
    stt_model: String,
    models_loading: bool,
    models_error: Option<String>,
    dictations: Vec<crate::core::history::HistoryRow>,
    clips: Vec<String>,
    notice: Option<Notice>,
    glyphs: Glyphs,
    sink: EventSink,
}

impl SettingsApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: std::path::PathBuf,
        hotkey_label: String,
        hotkey_detail: String,
        registered: bool,
        status: String,
        status_bad: bool,
        tab: Tab,
        sink: EventSink,
        cx: &mut Context<Self>,
    ) -> Self {
        let stt_model = read_stt_model(&store);
        let mut app = Self {
            focus: cx.focus_handle(),
            tab,
            dictations: History::new(&store).rows,
            clips: ClipboardHistory::new(&store).rows().to_vec(),
            store,
            hotkey_label,
            hotkey_detail,
            registered,
            status,
            status_bad,
            stt_models: Vec::new(),
            stt_model,
            models_loading: true,
            models_error: None,
            notice: None,
            glyphs: Glyphs::new(),
            sink,
        };
        app.load_models(cx);
        app
    }

    /// Reads the installed STT catalog off the main thread. The window paints
    /// first with "Looking for models…", then either a picker or the one
    /// sentence that says where to download one.
    fn load_models(&mut self, cx: &mut Context<Self>) {
        self.models_loading = true;
        let store = self.store.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    crate::core::bridge::Bridge::connect(&store)
                        .and_then(|bridge| bridge.stt_models())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.models_loading = false;
                match result {
                    Ok(models) => {
                        this.stt_models = models;
                        this.models_error = None;
                    }
                    Err(error) => {
                        this.stt_models.clear();
                        this.models_error = Some(error.message());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn model_label(&self) -> String {
        if self.stt_model.is_empty() {
            return "Meliora default".into();
        }
        self.stt_models
            .iter()
            .find(|model| model.id == self.stt_model)
            .map(|model| model.label.clone())
            .unwrap_or_else(|| self.stt_model.clone())
    }

    fn cycle_model(&mut self, cx: &mut Context<Self>) {
        if self.stt_models.is_empty() {
            self.set_notice(
                "Download a speech model in Meliora → Models, then reopen Settings.",
                cx,
            );
            return;
        }
        let mut ids = vec![String::new()];
        ids.extend(self.stt_models.iter().map(|model| model.id.clone()));
        let at = ids.iter().position(|id| *id == self.stt_model).unwrap_or(0);
        let next = ids[(at + 1) % ids.len()].clone();
        if let Err(error) = write_stt_model(&self.store, &next) {
            self.set_notice(error, cx);
            return;
        }
        self.stt_model = next;
        self.set_notice(format!("Model: {}", self.model_label()), cx);
    }

    fn refresh(&mut self) {
        self.dictations = History::new(&self.store).rows;
        self.clips = ClipboardHistory::new(&self.store).rows().to_vec();
    }

    fn set_notice(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notice = Some(Notice { text: text.into() });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(2400))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.notice.is_some() {
                    this.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn copy_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(text) = self.clips.get(index).cloned() else {
            return;
        };
        let store = self.store.clone();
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
        self.set_notice("Copied — paste it where you like", cx);
    }

    fn clear_all(&mut self, cx: &mut Context<Self>) {
        let mut history = History::new(&self.store);
        history.clear();
        let mut clips = ClipboardHistory::new(&self.store);
        clips.clear();
        self.refresh();
        self.set_notice("History cleared", cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.platform {
            match event.keystroke.key.as_str() {
                "w" => window.remove_window(),
                "q" => (self.sink)(UiEvent::Shell(ShellEvent::Quit)),
                "1" => {
                    self.tab = Tab::General;
                    cx.notify();
                }
                "2" => {
                    self.tab = Tab::History;
                    self.refresh();
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if event.keystroke.key == "escape" {
            window.remove_window();
        }
    }

    fn row(&self, label: &str, detail: &str, control: AnyElement) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(12.))
            .py(px(9.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(gpui::rgb(INK))
                            .child(SharedString::from(label.to_string())),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(gpui::rgb(INK_3))
                            .child(SharedString::from(detail.to_string())),
                    ),
            )
            // A long status (the whole connection error) used to take the row's
            // width and squeeze the label/detail column to one character per
            // line. The control gets a bounded column and the text keeps the
            // rest; it truncates in the control itself.
            .child(div().max_w(px(200.)).flex_shrink_0().child(control))
            .into_any_element()
    }

    fn chip(&self, text: &str, tint: u32) -> AnyElement {
        div()
            .px(px(9.))
            .py(px(4.))
            .rounded(px(7.))
            .bg(rgba(0xffffff14))
            .text_size(px(11.))
            .text_color(gpui::rgb(tint))
            .child(SharedString::from(text.to_string()))
            .into_any_element()
    }

    fn button(
        &self,
        id: &'static str,
        text: &str,
        cx: &mut Context<Self>,
        action: Action,
    ) -> AnyElement {
        div()
            .id(id)
            .px(px(10.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(rgba(0xffffff14))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(0xffffff22)))
            .text_size(px(11.))
            .text_color(gpui::rgb(INK_2))
            .child(SharedString::from(text.to_string()))
            .on_click(cx.listener(
                move |this, _: &gpui::ClickEvent, _window, cx| match action {
                    Action::ClearAll => this.clear_all(cx),
                    Action::CycleModel => this.cycle_model(cx),
                    Action::Copy(index) => this.copy_row(index, cx),
                    Action::Show(tab) => {
                        this.tab = tab;
                        this.refresh();
                        cx.notify();
                    }
                },
            ))
            .into_any_element()
    }

    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(24.))
            .pt(px(20.))
            .pb(px(12.))
            .child(self.glyphs.img("mic", Tint::Mint, 18.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .text_color(gpui::rgb(INK))
                            .child(SharedString::from("MelioraWisper")),
                    )
                    .child(div().text_size(px(11.)).text_color(gpui::rgb(INK_3)).child(
                        SharedString::from(
                            "Dictate anywhere — local capture, Meliora transcribes and polishes",
                        ),
                    )),
            )
            .child(
                div()
                    .id("wisper-close")
                    .w(px(26.))
                    .h(px(26.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(0xffffff1c)))
                    .child(self.glyphs.img("x", Tint::Ink3, 11.))
                    .on_click(
                        cx.listener(|_, _: &gpui::ClickEvent, window, _| window.remove_window()),
                    ),
            )
            .into_any_element()
    }

    fn tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(24.))
            .pb(px(8.));
        for tab in [Tab::General, Tab::History] {
            let active = self.tab == tab;
            let action = Action::Show(tab);
            row = row.child(
                div()
                    .id(tab.label())
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(active, |el| el.bg(rgba(0xffffff1a)))
                    .when(!active, |el| el.hover(|style| style.bg(rgba(0xffffff0e))))
                    .text_size(px(11.5))
                    .text_color(gpui::rgb(if active { INK } else { INK_3 }))
                    .child(SharedString::from(tab.label()))
                    .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, cx| {
                        if let Action::Show(tab) = action {
                            this.tab = tab;
                            this.refresh();
                            cx.notify();
                        }
                    })),
            );
        }
        row.into_any_element()
    }

    fn general_body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let hotkey = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(self.chip(&self.hotkey_label.clone(), INK))
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(if self.registered { MINT } else { RED }))
                    .child(SharedString::from(if self.registered {
                        "registered".to_string()
                    } else {
                        self.hotkey_detail.clone()
                    })),
            )
            .into_any_element();

        let connection = div()
            .text_size(px(11.))
            .text_color(gpui::rgb(if self.status_bad { RED } else { INK_2 }))
            .truncate()
            .child(SharedString::from(self.status.clone()))
            .into_any_element();

        let model_detail = if self.models_loading {
            "Looking for installed speech models…".to_string()
        } else if self.stt_models.is_empty() {
            match self.models_error.as_deref() {
                Some(error) if !error.is_empty() => format!("Could not read models: {error}"),
                _ => "No installed speech model. Download one in Meliora → Models.".to_string(),
            }
        } else {
            "Only downloaded models are listed; Meliora default follows its Settings".to_string()
        };
        let model_control = if self.models_loading {
            self.chip("Looking…", INK_3)
        } else if self.stt_models.is_empty() {
            self.chip("Download in Meliora", INK_3)
        } else {
            self.button(
                "wisper-stt-model",
                &self.model_label(),
                cx,
                Action::CycleModel,
            )
        };

        div()
            .flex()
            .flex_col()
            .child(self.row(
                "Shortcut",
                "Hold to dictate; tap twice to keep recording hands-free",
                hotkey,
            ))
            .child(self.row(
                "While recording",
                "✓ pastes into the focused field and keeps the text on the clipboard · ✕ discards",
                div().into_any_element(),
            ))
            .child(self.row(
                "Insertion",
                "Clipboard save → copy → Cmd/Ctrl+V; the dictation stays on the clipboard",
                div().into_any_element(),
            ))
            .child(self.row(
                "Desktop",
                "The Brain and the gate live in Meliora; this Mac keeps the microphone",
                connection,
            ))
            .child(self.row("Speech model", &model_detail, model_control))
            .child(self.row(
                "Clipboard history",
                "Last 20 items, cleared together with the dictation history",
                self.button(
                    "wisper-clear-general",
                    "Clear history",
                    cx,
                    Action::ClearAll,
                ),
            ))
            .into_any_element()
    }

    fn history_body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div().flex().flex_col().gap(px(3.));
        list = list.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.))
                        .text_color(gpui::rgb(INK_3))
                        .child(SharedString::from(format!(
                            "Dictations — {}",
                            self.dictations.len()
                        ))),
                )
                .child(self.button("wisper-clear", "Clear all", cx, Action::ClearAll)),
        );
        if self.dictations.is_empty() {
            list = list.child(
                div()
                    .py(px(6.))
                    .text_size(px(11.))
                    .text_color(gpui::rgb(INK_3))
                    .child(SharedString::from(
                        "Nothing yet — hold the hotkey and speak.",
                    )),
            );
        }
        for row in self.dictations.iter().take(8) {
            list = list.child(
                div()
                    .py(px(3.))
                    .text_size(px(11.))
                    .text_color(gpui::rgb(INK_2))
                    .truncate()
                    .child(SharedString::from(format!(
                        "{} · {} — {}",
                        row.at, row.app, row.text
                    ))),
            );
        }
        list = list.child(
            div()
                .mt(px(10.))
                .text_size(px(11.))
                .text_color(gpui::rgb(INK_3))
                .child(SharedString::from(format!(
                    "Clipboard — {} (row 1 is what is on it now)",
                    self.clips.len()
                ))),
        );
        for (index, text) in self.clips.iter().take(5).enumerate() {
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(3.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(px(11.))
                            .text_color(gpui::rgb(INK_2))
                            .child(SharedString::from(format!(
                                "{}  {}",
                                index + 1,
                                clip_preview(text)
                            ))),
                    )
                    .child(self.button(
                        if index == 0 {
                            "wisper-copy-0"
                        } else if index == 1 {
                            "wisper-copy-1"
                        } else if index == 2 {
                            "wisper-copy-2"
                        } else if index == 3 {
                            "wisper-copy-3"
                        } else {
                            "wisper-copy-4"
                        },
                        "Copy",
                        cx,
                        Action::Copy(index),
                    )),
            );
        }
        list.into_any_element()
    }

    fn footer(&self) -> AnyElement {
        let text = match &self.notice {
            Some(notice) => notice.text.clone(),
            None => self.status.clone(),
        };
        let bad = self.notice.is_none() && self.status_bad;
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .px(px(24.))
            .py(px(12.))
            .border_t_1()
            .border_color(rgba(0xffffff10))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(if bad { RED } else { INK_3 }))
                    .child(SharedString::from(text)),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(INK_3))
                    .child(SharedString::from("Everything stays on this Mac")),
            )
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
enum Action {
    ClearAll,
    CycleModel,
    Copy(usize),
    Show(Tab),
}

impl Render for SettingsApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.tab == Tab::History {
            self.refresh();
        }
        let body: AnyElement = match self.tab {
            Tab::General => self.general_body(cx),
            Tab::History => self.history_body(cx),
        };
        div()
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .rounded(px(18.))
            .bg(card())
            .border_1()
            .border_color(rgba(0xffffff12))
            .flex()
            .flex_col()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key(event, window, cx);
            }))
            .child(self.header(cx))
            .child(self.tabs(cx))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_hidden()
                    .px(px(24.))
                    .child(body),
            )
            .child(self.footer())
    }
}
