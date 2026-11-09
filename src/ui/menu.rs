//! The menu-bar menu, drawn by us.
//!
//! AppKit positions an `NSMenu` attached to a status item from that item's own
//! frame, and on this macOS the frame reports zero height: the menu is
//! presented off the top of the screen with alpha 0, so a click on the icon
//! looked like it did nothing. This popover is the same menu with a position we
//! choose — under the icon, inside the display — holding the same verbs.

use gpui::prelude::*;
use gpui::{
    div, px, rgba, AnyElement, Context, FocusHandle, IntoElement, KeyDownEvent, Render,
    SharedString, Window,
};

use crate::core::{EventSink, ShellEvent, UiEvent};
use crate::ui::glyph::Glyphs;
use crate::ui::icons::Tint;

pub const WIDTH: f32 = 232.;
pub const HEIGHT: f32 = 186.;

const INK: u32 = 0xf1f2f7;
const INK_3: u32 = 0x858994;

pub struct TrayMenu {
    pub focus: FocusHandle,
    sink: EventSink,
    glyphs: Glyphs,
    hotkey: String,
}

impl TrayMenu {
    pub fn new(hotkey: String, sink: EventSink, cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            sink,
            glyphs: Glyphs::new(),
            hotkey,
        }
    }

    fn row(
        &self,
        id: &'static str,
        glyph: Option<(&'static str, Tint)>,
        label: &str,
        hint: Option<String>,
        event: ShellEvent,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut row = div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(9.))
            .py(px(7.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|style| style.bg(rgba(0xffffff16)))
            .text_size(px(12.))
            .text_color(gpui::rgb(INK));
        row = match glyph {
            Some((name, tint)) => row.child(self.glyphs.img(name, tint, 13.)),
            None => row.child(div().w(px(13.))),
        };
        row = row.child(
            div()
                .flex_1()
                .min_w(px(0.))
                .child(SharedString::from(label.to_string())),
        );
        if let Some(hint) = hint {
            row = row.child(
                div()
                    .text_size(px(10.5))
                    .text_color(gpui::rgb(INK_3))
                    .child(SharedString::from(hint)),
            );
        }
        row.on_click(cx.listener(move |this, _: &gpui::ClickEvent, window, _| {
            (this.sink)(UiEvent::Shell(event));
            window.remove_window();
        }))
        .into_any_element()
    }

    fn rows(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(1.))
            .child(self.row(
                "wisper-menu-dictate",
                Some(("mic", Tint::Mint)),
                "Dictate",
                Some(self.hotkey.clone()),
                ShellEvent::Toggle,
                cx,
            ))
            .child(self.row(
                "wisper-menu-history",
                Some(("clock", Tint::Ink2)),
                "History",
                None,
                ShellEvent::ShowHistory,
                cx,
            ))
            .child(self.row(
                "wisper-menu-settings",
                Some(("sliders", Tint::Ink2)),
                "Settings…",
                None,
                ShellEvent::ShowSettings,
                cx,
            ))
            .child(div().mx(px(6.)).my(px(4.)).h(px(1.)).bg(rgba(0xffffff12)))
            .child(self.row(
                "wisper-menu-clear",
                None,
                "Clear history",
                None,
                ShellEvent::ClearHistory,
                cx,
            ))
            .child(self.row(
                "wisper-menu-quit",
                None,
                "Quit MelioraWisper",
                None,
                ShellEvent::Quit,
                cx,
            ))
            .into_any_element()
    }
}

impl Render for TrayMenu {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .rounded(px(12.))
            .bg(rgba(0x14141afa))
            .border_1()
            .border_color(rgba(0xffffff16))
            .p(px(6.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, _| {
                if event.keystroke.key == "escape" {
                    window.remove_window();
                }
            }))
            .child(self.rows(cx))
    }
}
