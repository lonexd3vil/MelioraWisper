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
use crate::core::hotkey::{self, HotkeyState};
use crate::core::models::{read_stt_model, state_sentence, write_stt_model, SttModel};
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
    /// Both chords, primary first; `capturing` names the slot being recorded.
    hotkeys: Vec<HotkeyState>,
    capturing: Option<usize>,
    status: String,
    status_bad: bool,
    stt_models: Vec<SttModel>,
    stt_model: String,
    models_loading: bool,
    models_error: Option<String>,
    /// The dropdown is open, and the lifecycle the desktop last reported for
    /// the chosen engine. Both are shown, never inferred from the label.
    model_menu: bool,
    model_state: String,
    /// The desktop's fraction and sentence for the chosen engine. `-1` is
    /// "no fraction", which is what a CoreML compile honestly reports.
    model_progress: f64,
    model_detail: String,
    /// Whether the next turn is formatted (cleaned and shaped) before it is
    /// inserted. Read from the store on open; the toggle writes it back.
    format_transcripts: bool,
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
        hotkeys: Vec<HotkeyState>,
        status: String,
        status_bad: bool,
        tab: Tab,
        sink: EventSink,
        cx: &mut Context<Self>,
    ) -> Self {
        let stt_model = read_stt_model(&store);
        let format_transcripts = crate::core::models::read_format_transcripts(&store);
        let mut app = Self {
            focus: cx.focus_handle(),
            tab,
            dictations: History::new(&store).rows,
            clips: ClipboardHistory::new(&store).rows().to_vec(),
            store,
            hotkeys,
            capturing: None,
            status,
            status_bad,
            stt_models: Vec::new(),
            stt_model,
            models_loading: true,
            models_error: None,
            model_menu: false,
            model_state: "idle".to_string(),
            model_progress: -1.0,
            model_detail: String::new(),
            format_transcripts,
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
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // `store` is this app's own config dir; the desktop writes
                    // its discovery file under the platform app-support root.
                    // Asking the wrong root made every model read fail with a
                    // port probe's guess instead of the desktop's answer.
                    crate::core::bridge::Bridge::connect(&crate::core::data_root())
                        .and_then(|bridge| bridge.stt_models())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.models_loading = false;
                match result {
                    Ok(models) => {
                        let chosen = models.iter().find(|model| model.id == this.stt_model);
                        this.model_state = chosen
                            .map(|model| model.state.clone())
                            .unwrap_or_else(|| "idle".to_string());
                        this.model_progress = chosen.map(|model| model.progress).unwrap_or(-1.0);
                        this.model_detail =
                            chosen.map(|model| model.detail.clone()).unwrap_or_default();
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

    /// Writes the choice and asks the desktop to load it now.
    ///
    /// The state that comes back is the desktop's, not ours: `preparing` while
    /// its weights download or compile, `ready` once the engine is resident,
    /// `failed` with its own reason. The load answers immediately and the rest
    /// is watched through `/state`, so a first dictation is not the thing that
    /// discovers a cold engine and neither request has to outlive a download.
    fn pick_model(&mut self, index: usize, cx: &mut Context<Self>) {
        let previous = self.stt_model.clone();
        let next = if index == 0 {
            String::new()
        } else {
            match self.stt_models.get(index - 1) {
                Some(model) => model.id.clone(),
                None => return,
            }
        };
        if let Err(error) = write_stt_model(&self.store, &next) {
            self.set_notice(error, cx);
            return;
        }
        self.stt_model = next.clone();
        self.model_menu = false;
        if next.is_empty() {
            self.model_state = "idle".to_string();
            self.model_progress = -1.0;
            self.model_detail.clear();
            // The override is gone, so nothing will ask for the old engine
            // again. Release it rather than leaving a model resident that no
            // setting names, and say which one was let go.
            if previous.is_empty() {
                self.set_notice("Model: Meliora default", cx);
            } else {
                self.set_notice(format!("Model: Meliora default — releasing {previous}"), cx);
                cx.spawn(async move |this, cx| {
                    let released = cx
                        .background_executor()
                        .spawn(async move {
                            let bridge =
                                crate::core::bridge::Bridge::connect(&crate::core::data_root())?;
                            bridge.unload_model(&previous)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| match released {
                        Ok(state) => this.set_notice(
                            format!(
                                "Model: Meliora default — previous engine {}",
                                if state.settled() {
                                    "released"
                                } else {
                                    "still preparing"
                                }
                            ),
                            cx,
                        ),
                        Err(error) => this.set_notice(
                            format!(
                                "Model: Meliora default — the previous engine could not be \
                                 released: {}",
                                error.message()
                            ),
                            cx,
                        ),
                    });
                })
                .detach();
            }
            return;
        }
        self.model_state = "preparing".to_string();
        self.model_progress = -1.0;
        self.model_detail.clear();
        self.set_notice(format!("Model: {} — preparing", self.model_label()), cx);
        cx.spawn(async move |this, cx| {
            // The first request starts the work and comes back at once. If it
            // fails before the work exists (the desktop is closed, the engine
            // is unknown) there is nothing to poll, and the sentence belongs
            // on screen.
            let started = cx
                .background_executor()
                .spawn({
                    let next = next.clone();
                    async move {
                        let bridge =
                            crate::core::bridge::Bridge::connect(&crate::core::data_root())?;
                        bridge.load_model(&next)
                    }
                })
                .await;
            let mut state = match started {
                Ok(state) => state,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.model_state = "failed".to_string();
                        this.model_detail = error.message();
                        this.set_notice(
                            format!("Could not load the model: {}", error.message()),
                            cx,
                        );
                    });
                    return;
                }
            };
            let deadline = std::time::Instant::now() + Duration::from_secs(30 * 60);
            while !state.settled() && std::time::Instant::now() < deadline {
                let shown = state.clone();
                let alive = this.update(cx, |this, cx| {
                    this.model_state = shown.state.clone();
                    this.model_progress = shown.progress;
                    this.model_detail = shown.detail.clone();
                    // The open selector's row reads the catalog, so keep the
                    // matching entry current while this window is the one
                    // watching the load.
                    if let Some(model) = this.stt_models.iter_mut().find(|model| model.id == next) {
                        model.state = shown.state.clone();
                        model.progress = shown.progress;
                        model.detail = shown.detail.clone();
                        model.available = shown.state != "failed";
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(750))
                    .await;
                let polled = cx
                    .background_executor()
                    .spawn({
                        let next = next.clone();
                        async move {
                            let bridge =
                                crate::core::bridge::Bridge::connect(&crate::core::data_root())?;
                            bridge.model_state(&next)
                        }
                    })
                    .await;
                match polled {
                    Ok(next_state) => state = next_state,
                    Err(error) => {
                        let _ = this.update(cx, |this, cx| {
                            this.model_state = "failed".to_string();
                            this.model_detail = error.message();
                            this.set_notice(
                                format!("Lost track of the model load: {}", error.message()),
                                cx,
                            );
                        });
                        return;
                    }
                }
            }
            // The catalog now carries the settled lifecycle, so refresh it
            // rather than leaving the row at the last frame this loop saw.
            let models = cx
                .background_executor()
                .spawn(async move {
                    crate::core::bridge::Bridge::connect(&crate::core::data_root())
                        .and_then(|bridge| bridge.stt_models())
                })
                .await
                .ok();
            let shown = state.clone();
            let _ = this.update(cx, |this, cx| {
                this.model_state = shown.state.clone();
                this.model_progress = shown.progress;
                this.model_detail = shown.detail.clone();
                if let Some(models) = models {
                    this.stt_models = models;
                }
                let sentence = shown.sentence();
                this.set_notice(format!("Model: {} — {}", this.model_label(), sentence), cx);
            });
        })
        .detach();
    }

    /// One row of the open selector: a name, its state, and which one is
    /// chosen. `0` is Meliora's own choice, then the catalog's order.
    fn model_option(
        &self,
        id: &'static str,
        index: usize,
        label: &str,
        state: &str,
        chosen: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(7.))
            .cursor_pointer()
            .when(chosen, |el| el.bg(rgba(0xffffff1a)))
            .hover(|style| style.bg(rgba(0xffffff0e)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(gpui::rgb(INK))
                    .child(SharedString::from(label.to_string())),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(INK_3))
                    .child(SharedString::from(state.to_string())),
            )
            .on_click(cx.listener(move |this, _: &gpui::ClickEvent, _window, cx| {
                this.pick_model(index, cx);
            }))
            .into_any_element()
    }

    fn model_options(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div().flex().flex_col().gap(px(2.)).py(px(4.));
        list = list.child(self.model_option(
            "wisper-model-default",
            0,
            "Meliora default",
            "follows Meliora's Settings",
            self.stt_model.is_empty(),
            cx,
        ));
        let models = self.stt_models.clone();
        for (offset, model) in models.iter().enumerate() {
            let label = model.label.clone();
            let state = model.sentence();
            list = list.child(self.model_option(
                if offset == 0 {
                    "wisper-model-0"
                } else if offset == 1 {
                    "wisper-model-1"
                } else if offset == 2 {
                    "wisper-model-2"
                } else {
                    "wisper-model-n"
                },
                offset + 1,
                &label,
                &state,
                self.stt_model == model.id,
                cx,
            ));
        }
        list.into_any_element()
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

    /// Flip the formatting toggle and keep the settings file in step. The
    /// in-memory answer is what the next turn reads, so it moves even when the
    /// write fails; the notice then names the failure rather than pretending.
    fn set_format(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Err(error) = crate::core::models::write_format_transcripts(&self.store, on) {
            self.set_notice(error, cx);
            return;
        }
        self.format_transcripts = on;
        self.set_notice(
            if on {
                "Formatting: on"
            } else {
                "Formatting: off"
            },
            cx,
        );
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.capturing.is_some() {
            let key = event.keystroke.key.to_lowercase();
            if key == "escape" {
                self.capturing = None;
                self.set_notice("Shortcut unchanged", cx);
                return;
            }
            // A modifier alone is half a chord, not a key to bind: keeping the
            // capture open is what lets a person hold Ctrl, then press Space.
            if matches!(
                key.as_str(),
                "control"
                    | "ctrl"
                    | "shift"
                    | "alt"
                    | "option"
                    | "platform"
                    | "cmd"
                    | "meta"
                    | "super"
                    | "fn"
                    | "function"
            ) {
                return;
            }
            let modifiers = event.keystroke.modifiers;
            self.capture_hotkey(&key, &modifiers, cx);
            return;
        }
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

    fn rebind_hotkeys(&mut self, cx: &mut Context<Self>) {
        self.hotkeys = crate::host::rebind(&self.store, self.sink.clone());
        (self.sink)(UiEvent::Shell(ShellEvent::HotkeysChanged));
        cx.notify();
    }

    fn edit_hotkey(&mut self, index: usize, cx: &mut Context<Self>) {
        self.capturing = Some(index);
        self.notice = None;
        cx.notify();
    }

    fn clear_hotkey(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Err(error) = hotkey::write_spec(&self.store, index, "") {
            self.set_notice(error, cx);
            return;
        }
        self.rebind_hotkeys(cx);
        self.set_notice("Second shortcut removed", cx);
    }

    /// A keystroke captured in this window is the chord the OS will see, so
    /// there is no second translation table to disagree with it.
    fn capture_hotkey(&mut self, key: &str, modifiers: &gpui::Modifiers, cx: &mut Context<Self>) {
        let Some(index) = self.capturing else {
            return;
        };
        let Some(spec) = hotkey::spec_for(
            key,
            modifiers.control,
            modifiers.platform,
            modifiers.alt,
            modifiers.shift,
        ) else {
            self.set_notice(
                "That is not a shortcut key — use a letter, a digit, space, Tab or an arrow.",
                cx,
            );
            return;
        };
        let label = hotkey::display_label(&spec);
        let taken = self
            .hotkeys
            .iter()
            .enumerate()
            .any(|(other, state)| other != index && state.is_set() && state.label == label);
        if taken {
            self.capturing = None;
            self.set_notice("That is already your other shortcut", cx);
            return;
        }
        if let Err(error) = hotkey::write_spec(&self.store, index, &spec) {
            self.capturing = None;
            self.set_notice(error, cx);
            return;
        }
        self.capturing = None;
        self.rebind_hotkeys(cx);
        if self
            .hotkeys
            .get(index)
            .is_some_and(|state| state.registered)
        {
            self.set_notice(format!("Shortcut: {label}"), cx);
        } else {
            self.set_notice(
                "Saved, but the system refused it — another app may already own that chord.",
                cx,
            );
        }
    }

    fn shortcut_rows(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut rows = div().flex().flex_col();
        for index in 0..2 {
            let state = self
                .hotkeys
                .get(index)
                .cloned()
                .unwrap_or_else(HotkeyState::unset);
            let capturing = self.capturing == Some(index);
            let title = if index == 0 {
                "Shortcut"
            } else {
                "Second shortcut"
            };
            let detail = if capturing {
                "Press a modifier plus a key now; Esc cancels."
            } else if index == 0 {
                "Hold to dictate; tap twice to keep recording hands-free"
            } else if state.is_set() {
                "Either chord summons Wisper."
            } else {
                "Optional — a second chord that does the same thing"
            };
            let mut control = div().flex().items_center().gap(px(6.));
            if capturing {
                control = control.child(self.chip("Press a combination…", MINT));
            } else if state.is_set() {
                control = control.child(self.chip(&state.label, INK));
                control = control.child(self.button(
                    if index == 0 {
                        "wisper-hotkey-change"
                    } else {
                        "wisper-hotkey-change-2"
                    },
                    "Change",
                    cx,
                    Action::Edit(index),
                ));
                if index == 1 {
                    control = control.child(self.button(
                        "wisper-hotkey-clear-2",
                        "Remove",
                        cx,
                        Action::Clear(1),
                    ));
                }
                let (text, tint) = if state.registered {
                    ("registered".to_string(), MINT)
                } else {
                    (state.detail.clone(), RED)
                };
                control = control.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(gpui::rgb(tint))
                        .child(SharedString::from(text)),
                );
            } else {
                control = control.child(self.button(
                    "wisper-hotkey-add-2",
                    "Add shortcut",
                    cx,
                    Action::Edit(index),
                ));
            }
            rows = rows.child(self.row(title, detail, control.into_any_element()));
        }
        rows.into_any_element()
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
            .on_click(
                cx.listener(move |this, _: &gpui::ClickEvent, window, cx| match action {
                    Action::ClearAll => this.clear_all(cx),
                    Action::ToggleModelMenu => {
                        this.model_menu = !this.model_menu;
                        cx.notify();
                    }
                    Action::ToggleFormat => {
                        this.set_format(!this.format_transcripts, cx);
                    }
                    Action::Copy(index) => this.copy_row(index, cx),
                    Action::Edit(index) => {
                        window.focus(&this.focus);
                        this.edit_hotkey(index, cx);
                    }
                    Action::Clear(index) => this.clear_hotkey(index, cx),
                    Action::Show(tab) => {
                        this.tab = tab;
                        this.refresh();
                        cx.notify();
                    }
                }),
            )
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
                    // No titlebar to grab, so the header is the handle: a
                    // panel that follows the pointer also has to be movable
                    // by hand, not pinned to the centre it opened at.
                    .on_mouse_down(gpui::MouseButton::Left, |_, window, _| {
                        window.start_window_move()
                    })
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
        let hotkeys = self.shortcut_rows(cx);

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
        } else if self.stt_model.is_empty() {
            "Meliora follows its own Settings".to_string()
        } else {
            state_sentence(&self.model_state, self.model_progress, &self.model_detail)
        };
        let model_control = if self.models_loading {
            self.chip("Looking…", INK_3)
        } else if self.stt_models.is_empty() {
            self.chip("Download in Meliora", INK_3)
        } else {
            self.button(
                "wisper-stt-model",
                &format!(
                    "{} {}",
                    self.model_label(),
                    if self.model_menu { "▴" } else { "▾" }
                ),
                cx,
                Action::ToggleModelMenu,
            )
        };

        div()
            .flex()
            .flex_col()
            .child(hotkeys)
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
                "Formatting",
                "Ask the Brain to clean and shape the dictated text before it is inserted",
                self.button(
                    "wisper-format",
                    if self.format_transcripts { "On" } else { "Off" },
                    cx,
                    Action::ToggleFormat,
                ),
            ))
            .child(self.row(
                "Desktop",
                "The Brain and the gate live in Meliora; this Mac keeps the microphone",
                connection,
            ))
            .child(self.row("Speech model", &model_detail, model_control))
            .children(self.model_menu.then(|| self.model_options(cx)))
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
        // An error sentence is the only way to see what the desktop said, so
        // it wraps to three lines instead of losing its end to an ellipsis;
        // the reassurance line steps aside to give it the width.
        let notice_shown = self.notice.is_some();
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
                    .line_clamp(3)
                    .line_height(px(14.))
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(if bad { RED } else { INK_3 }))
                    .child(SharedString::from(text)),
            )
            .children((!notice_shown).then(|| {
                div()
                    .flex_shrink_0()
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(INK_3))
                    .child(SharedString::from("Everything stays on this Mac"))
            }))
            .into_any_element()
    }
}

#[derive(Clone, Copy)]
enum Action {
    ClearAll,
    ToggleModelMenu,
    Copy(usize),
    Show(Tab),
    /// Record a new chord for one slot.
    Edit(usize),
    /// Forget the chord in one slot.
    Clear(usize),
    /// Flip whether the next turn is formatted before it is inserted.
    ToggleFormat,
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
                    .id("settings-scroll")
                    .overflow_y_scroll()
                    .px(px(24.))
                    .child(body),
            )
            .child(self.footer())
    }
}
