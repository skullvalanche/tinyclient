//! The thread pane at the far right of the conversation: its root message and replies above
//! its own composer. All message and composer drawing is shared with the conversation column.

use crate::app::App;
use crate::ui::{composer, messages};
use ratatui::layout::Rect;
use ratatui::Frame;

pub fn draw(frame: &mut Frame, app: &App, messages_area: Rect, composer_area: Rect) {
    messages::draw_thread(frame, app, messages_area);
    composer::draw_thread(frame, app, composer_area);
}
