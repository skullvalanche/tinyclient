//! The leave confirmation overlay for channel actions.

use crate::app::App;
use crate::channel;
use crate::text;
use crate::ui;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;

fn geometry(width: u16, height: u16) -> Option<(Rect, Rect)> {
    if width < 12 || height < 5 {
        return None;
    }
    let w = width.saturating_sub(4).clamp(12, 74);
    let h = 6.min(height);
    let x = width.saturating_sub(w) / 2;
    let y = height.saturating_sub(h) / 2;
    let rect = Rect::new(x, y, w, h);
    let inner = ui::inner(rect);
    (inner.width > 0 && inner.height >= 3).then_some((rect, inner))
}

pub fn draw(frame: &mut Frame, app: &App) {
    let Some(confirm) = app.leave_confirm.as_ref() else {
        return;
    };
    let Some((rect, inner)) = geometry(frame.area().width, frame.area().height) else {
        return;
    };
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .title(" Leave confirmation ")
        .border_style(Style::default().fg(Color::LightRed));
    frame.render_widget(block, rect);
    let width = usize::from(inner.width);
    let lines = vec![
        Line::from(Span::styled(
            text::truncate(&channel::leave_title(confirm), width),
            Style::default()
                .fg(Color::LightRed)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            text::truncate(channel::leave_body(confirm.network), width),
            Style::default().fg(Color::Yellow),
        )),
        Line::from(Span::styled(
            text::truncate("Press y or Enter to confirm, n or Esc to cancel.", width),
            Style::default().fg(Color::Gray),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}
