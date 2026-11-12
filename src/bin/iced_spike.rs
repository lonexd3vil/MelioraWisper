//! Spike: the MelioraWisper pill in iced, before the real port.
//!
//! Not the product UI. This exists to answer three questions on this machine
//! with this toolchain, because the answers decide how the port is shaped:
//!
//! 1. Does iced build and link here at all?
//! 2. Does a transparent, undecorated, always-on-top pop-up window come up in
//!    the pill's own geometry (300 × 64, the card drawn by us)?
//! 3. Does `canvas` draw the wave column-by-column at the size the pill uses,
//!    which is the one part of the GPUI view with no widget equivalent?
//!
//! Run it with `cargo run --bin iced-spike`. Escape quits.

use iced::widget::canvas::{self, Canvas, Frame, LineCap, Path, Stroke};
use iced::widget::{container, text};
use iced::{window, Alignment, Color, Element, Length, Point, Rectangle, Renderer, Size, Theme};

const WINDOW_W: f32 = 300.0;
const WINDOW_H: f32 = 64.0;
const CARD_W: f32 = 168.0;
const CARD_H: f32 = 38.0;
const RADIUS: f32 = 19.0;
const COLUMNS: usize = 28;

fn main() -> iced::Result {
    iced::application("MelioraWisper", App::update, App::view)
        .theme(|_| Theme::Dark)
        .window(window::Settings {
            transparent: true,
            decorations: false,
            resizable: false,
            level: window::Level::AlwaysOnTop,
            ..window::Settings::default()
        })
        .window_size(Size::new(WINDOW_W, WINDOW_H))
        .antialiasing(true)
        .subscription(App::subscription)
        .run()
}

#[derive(Debug, Clone, Copy)]
enum Message {
    Quit,
}

struct App {
    /// A resting tape: the pinned silhouette the pill falls back to when the
    /// meter has nothing to say. Real frames replace this from `LevelFrame`.
    tape: [f32; COLUMNS],
}

impl Default for App {
    fn default() -> Self {
        Self {
            tape: std::array::from_fn(|index| {
                let phase = index as f32 / COLUMNS as f32 * std::f32::consts::TAU;
                (phase.sin() * 0.25 + 0.6).clamp(0.15, 1.0)
            }),
        }
    }
}

impl App {
    fn subscription(&self) -> iced::Subscription<Message> {
        iced::keyboard::on_key_press(|key, _modifiers| {
            matches!(
                key,
                iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape)
            )
            .then_some(Message::Quit)
        })
    }

    fn update(&mut self, message: Message) -> iced::Task<Message> {
        match message {
            Message::Quit => iced::exit(),
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let card = container(
            Canvas::new(Wave { tape: self.tape })
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .width(Length::Fixed(CARD_W))
        .height(Length::Fixed(CARD_H))
        .padding(8)
        .style(|_theme| container::Style {
            background: Some(Color::from_rgba(0.08, 0.08, 0.1, 0.82).into()),
            border: iced::Border {
                radius: RADIUS.into(),
                width: 1.0,
                color: Color::from_rgba(1.0, 1.0, 1.0, 0.10),
            },
            ..container::Style::default()
        });

        container(card)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Alignment::Center)
            .align_y(Alignment::End)
            .padding(iced::Padding::new(0.0).bottom(13.0))
            .into()
    }
}

/// The wave, drawn with the same rule the GPUI view uses: one bar per column,
/// height from the frame, rounded caps, a single tint.
struct Wave {
    tape: [f32; COLUMNS],
}

impl<Message> canvas::Program<Message> for Wave {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: iced::mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let width = bounds.width;
        let height = bounds.height;
        let slot = width / COLUMNS as f32;
        let bar = (slot * 0.42).max(1.5);
        let mid = height / 2.0;

        for (index, level) in self.tape.iter().enumerate() {
            let level = level.clamp(0.0, 1.0);
            let half = (level * (height / 2.0 - 2.0)).max(1.0);
            let x = slot * (index as f32 + 0.5);
            let path = Path::rounded_rectangle(
                Point::new(x - bar / 2.0, mid - half),
                Size::new(bar, half * 2.0),
                (bar / 2.0).into(),
            );
            // The tape brightens toward the middle, the way a voice reads.
            let emphasis = 0.35 + 0.45 * level;
            frame.stroke(
                &path,
                Stroke::default()
                    .with_width(bar)
                    .with_color(Color::from_rgba(0.92, 0.93, 1.0, emphasis)),
            );
        }

        vec![frame.into_geometry()]
    }
}

/// The label is not drawn in the spike; keeping the import honest is cheaper
/// than deleting it and re-adding it in the port.
#[allow(dead_code)]
fn label() -> Element<'static, Message> {
    text("Listening…").size(12).into()
}

#[allow(dead_code)]
fn cap_stroke() -> Stroke<'static> {
    Stroke {
        line_cap: LineCap::Round,
        ..Stroke::default()
    }
}
