//! The composer area below the messages.
//!
//! Phase 1 is read-only, so this pane only says so. Phase 2 task B puts the multiline editor,
//! reply, mention and `:emoji:` completion here and sends `Send`, `Retry`, `Discard`, `Typing`,
//! `SetDraft`, `Edit` and `Delete`.

use crate::app::App;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let block = Block::bordered().title(" Composer ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let words = if app.open.is_some() {
        "Read-only in Phase 1. Sending arrives in Phase 2."
    } else {
        "Choose a conversation, then read it."
    };
    frame.render_widget(
        Paragraph::new(words).style(Style::default().fg(Color::DarkGray)),
        inner,
    );
}
