//! The open conversation, read-only in Phase 1: sender, wrapped plain text, scrolling and
//! paging back. Phase 2 task A replaces the plain body with rich spans and media; task C adds
//! reactions and the thread pane; task B owns the composer below it.

use crate::app::{App, OpenConversation};
use crate::text;
use protocol::{Message, MessageKind, SendState};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

/// The wrapped lines of a conversation and, for each line, which message it came from. The
/// index matters for knowing which messages are on screen (MarkRead) and for anchoring pages.
#[derive(Debug, Default)]
pub struct MessageLayout {
    pub lines: Vec<Line<'static>>,
    pub line_messages: Vec<Option<usize>>,
}

/// Lays out the messages of one conversation at `width` columns, oldest first.
pub fn layout(messages: &[Message], width: usize) -> MessageLayout {
    let mut out = MessageLayout::default();
    if width == 0 {
        return out;
    }
    for (index, message) in messages.iter().enumerate() {
        if message.kind == MessageKind::System {
            for mut line in text::message_lines(message, width) {
                line.style = Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC);
                out.lines.push(line);
                out.line_messages.push(Some(index));
            }
            continue;
        }
        if message.deleted {
            for line in text::message_lines(message, width) {
                out.lines.push(line);
                out.line_messages.push(Some(index));
            }
            continue;
        }
        let mut header = message.shown_sender().to_owned();
        if message.edited {
            header.push_str(" (edited)");
        }
        match &message.state {
            SendState::Sent => {}
            SendState::Pending => header.push_str(" (sending)"),
            SendState::Failed { reason } => header.push_str(&format!(" (failed: {reason})")),
        }
        let style = if message.outgoing {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::BOLD)
        };
        out.lines
            .push(Line::from(Span::styled(header, style)));
        out.line_messages.push(Some(index));

        let body = text::message_lines(message, width);
        if body.is_empty() {
            // A plain placeholder until Phase 2 task A draws real attachment and file rows.
            for attachment in &message.attachments {
                out.lines.push(Line::from(Span::styled(
                    format!("[attachment: {}]", attachment.name),
                    Style::default().fg(Color::DarkGray),
                )));
                out.line_messages.push(Some(index));
            }
        } else {
            for line in body {
                out.lines.push(line);
                out.line_messages.push(Some(index));
            }
        }
    }
    out
}

/// The newest sent message with at least one line inside the viewport, if any.
pub fn visible_newest(
    messages: &[Message],
    width: usize,
    height: usize,
    offset_from_bottom: usize,
) -> Option<&Message> {
    if width == 0 || height == 0 || messages.is_empty() {
        return None;
    }
    let laid = layout(messages, width);
    let total = laid.lines.len();
    let offset = offset_from_bottom.min(total.saturating_sub(height));
    let end = total.saturating_sub(offset);
    let start = end.saturating_sub(height);
    let mut newest: Option<usize> = None;
    for index in laid.line_messages[start..end].iter().flatten() {
        if messages[*index].state == SendState::Sent
            && !messages[*index].deleted
            && newest.is_none_or(|prev| *index > prev)
        {
            newest = Some(*index);
        }
    }
    newest.map(|index| &messages[index])
}

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let title = app
        .open
        .as_ref()
        .map_or_else(|| "Messages".to_owned(), |pane| pane.row.title.clone());
    let title = text::truncate(&title, usize::from(area.width.saturating_sub(4)).max(1));
    let block = Block::bordered().title(format!(" {title} "));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let Some(pane) = app.open.as_ref() else {
        frame.render_widget(
            Paragraph::new("Select a conversation on the left.")
                .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    };
    if !pane.loaded {
        frame.render_widget(
            Paragraph::new("Loading messages…").style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }
    if pane.messages.is_empty() {
        frame.render_widget(
            Paragraph::new("No messages.").style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }
    let laid = layout(&pane.messages, usize::from(inner.width));
    let total = laid.lines.len();
    let height = usize::from(inner.height);
    let offset = pane.offset_from_bottom.min(total.saturating_sub(height));
    let end = total.saturating_sub(offset);
    let start = end.saturating_sub(height);
    for (row, line) in laid.lines[start..end].iter().enumerate() {
        let y = inner.y + row as u16;
        frame.render_widget(
            Paragraph::new(line.clone()),
            Rect::new(inner.x, y, inner.width, 1),
        );
    }
    if pane.older && !pane.loading_older && start == 0 {
        // A quiet hint that scrolling up loads what came before.
        let width = usize::from(inner.width);
        if width > 0 {
            frame.render_widget(
                Paragraph::new(text::truncate("↑ older messages", width))
                    .style(Style::default().fg(Color::DarkGray)),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
        }
    }
}

/// Lines of one conversation at the current pane width, for the app's scroll bounds.
pub fn line_count(pane: &OpenConversation, width: usize) -> usize {
    layout(&pane.messages, width).lines.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, sender: &str, text: &str) -> Message {
        Message::plain(id, sender, text, 1, false)
    }

    #[test]
    fn layout_has_a_sender_line_and_wrapped_body() {
        let messages = vec![message("1", "Ada", "one two three four")];
        let laid = layout(&messages, 8);
        let rendered: Vec<String> = laid.lines.iter().map(ToString::to_string).collect();
        assert_eq!(rendered[0], "Ada");
        assert_eq!(&rendered[1..], &["one two", "three", "four"]);
        assert!(laid.line_messages.iter().all(|index| *index == Some(0)));
    }

    #[test]
    fn visible_newest_skips_failed_and_messages_below_the_fold() {
        let mut first = message("1", "Ada", "old");
        let mut second = message("2", "Ada", "new");
        second.state = SendState::Failed {
            reason: "webhook".into(),
        };
        let messages = vec![first.clone(), second];
        let newest = visible_newest(&messages, 40, 4, 0).unwrap();
        assert_eq!(newest.id, "1");

        first.state = SendState::Pending;
        let messages = vec![first];
        assert!(visible_newest(&messages, 40, 2, 0).is_none());
    }

    #[test]
    fn offset_moves_the_viewport_up() {
        let messages: Vec<Message> = (0..10)
            .map(|n| message(&n.to_string(), "Ada", &format!("line {n}")))
            .collect();
        // Each message is two lines (sender and body): 20 lines. Height 4 shows the last two.
        let newest = visible_newest(&messages, 40, 4, 0).unwrap();
        assert_eq!(newest.id, "9");
        let newest = visible_newest(&messages, 40, 4, 16).unwrap();
        assert_eq!(newest.id, "1");
    }
}
