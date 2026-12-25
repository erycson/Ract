//! The default overlay: a bar across the top of the window that says what the connection is doing, drawn over the last frame.

use aura_layout::{Align, Color, ComputedRect, Style};
use aura_render::DisplayCommand;

use crate::ConnState;

/// The bar's height, and its text's size and line height, in CSS pixels.
const BAR_HEIGHT: f32 = 36.0;
const FONT_SIZE: f32 = 14.0;
const LINE_HEIGHT: f32 = 1.25;

/// The bar for a connection state, across a window `width` CSS pixels wide. Empty when the connection is up: the frame is
/// all there is to show.
pub fn banner(state: ConnState, width: f32, _height: f32) -> Vec<DisplayCommand> {
    let text = match state {
        ConnState::Online => return Vec::new(),
        ConnState::Connecting => "Connecting and loading the app...",
        ConnState::Unanswered => "The server is not answering...",
        ConnState::Reconnecting => "Connection lost. Reconnecting...",
        ConnState::Offline => "Offline. Still trying to reconnect.",
        ConnState::Unchecked => "The server cannot check who you are right now. Trying again...",
        ConnState::Busy => "The server is busy or has all the connections it takes. Trying again...",
        ConnState::Expired => "The session ended. Starting a new one...",
    };
    let bar = ComputedRect { x: 0.0, y: 0.0, width, height: BAR_HEIGHT };
    let text_height = FONT_SIZE * LINE_HEIGHT;
    let text_rect = ComputedRect { x: 0.0, y: (BAR_HEIGHT - text_height) / 2.0, width, height: text_height };
    vec![
        DisplayCommand::Quad {
            rect: bar,
            style: Style { background_color: Color::rgba(40, 40, 40, 0.92), ..Style::default() },
        },
        DisplayCommand::Text {
            rect: text_rect,
            text: text.to_string(),
            font_size: FONT_SIZE,
            font_weight: 400,
            rotation: (0.0, 0.0, 0.0),
            italic: false,
            underline: false,
            strikeout: false,
            line_height: LINE_HEIGHT,
            letter_spacing: 0.0,
            align: Align::Center,
            color: Color::WHITE,
        },
    ]
}
