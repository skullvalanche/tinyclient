//! The open conversation, read-only in Phase 1: day separators, sender groups, times, wrapped
//! plain text, scrolling and paging back. Phase 2 task A replaces the plain body with rich spans
//! and media; task C adds reactions and the thread pane; task B owns the composer below it.

use crate::app::{App, OpenConversation};
use crate::text;
use crate::time;
use protocol::{Message, MessageKind, SendState};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

/// Consecutive messages from one sender within this many seconds share a name line.
pub const GROUP_GAP_SECONDS: i64 = 5 * 60;

/// The wrapped lines of a conversation and, for each line, which message it came from. The
/// index matters for knowing which messages are on screen (MarkRead) and for anchoring pages.
/// Day separators and blank lines between groups carry `None`, so they never mark a message read.
#[derive(Debug, Default)]
pub struct MessageLayout {
    pub lines: Vec<Line<'static>>,
    pub line_messages: Vec<Option<usize>>,
}

fn sender_continues(before: &Message, message: &Message) -> bool {
    if before.outgoing != message.outgoing {
        return false;
    }
    if !before.sender.id.is_empty() || !message.sender.id.is_empty() {
        return before.sender.id == message.sender.id;
    }
    before.shown_sender() == message.shown_sender()
}

fn continues(before: &Message, message: &Message) -> bool {
    before.kind == MessageKind::Normal
        && message.kind == MessageKind::Normal
        && sender_continues(before, message)
        && (0..=GROUP_GAP_SECONDS).contains(&(message.sent - before.sent))
}

fn state_words(message: &Message) -> String {
    let mut words = String::new();
    if message.edited {
        words.push_str(" (edited)");
    }
    match &message.state {
        SendState::Sent => {}
        SendState::Pending => words.push_str(" (sending)"),
        SendState::Failed { reason } => words.push_str(&format!(" (failed: {reason})")),
    }
    words
}

fn name_line(message: &Message) -> Line<'static> {
    let style = if message.outgoing {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    let mut spans = vec![Span::styled(
        message.shown_sender().to_owned(),
        style,
    )];
    let state = state_words(message);
    if !state.is_empty() {
        spans.push(Span::styled(state, style));
    }
    spans.push(Span::raw("  "));
    spans.push(Span::styled(
        time::clock(message.sent),
        Style::default().fg(Color::DarkGray),
    ));
    Line::from(spans)
}

fn continuation_time_line(message: &Message) -> Line<'static> {
    Line::from(Span::styled(
        format!("  {}{}", time::clock(message.sent), state_words(message)),
        Style::default().fg(Color::DarkGray),
    ))
}

fn push_line(out: &mut MessageLayout, line: Line<'static>, message: Option<usize>) {
    out.lines.push(line);
    out.line_messages.push(message);
}

fn push_blank(out: &mut MessageLayout) {
    push_line(out, Line::default(), None);
}

/// Lays out the messages of one conversation at `width` columns, oldest first, using `now` for
/// the local day labels.
pub fn layout(messages: &[Message], width: usize, now: i64) -> MessageLayout {
    let mut out = MessageLayout::default();
    if width == 0 {
        return out;
    }
    let mut last_day: Option<(i32, i32)> = None;
    let mut previous: Option<&Message> = None;
    for (index, message) in messages.iter().enumerate() {
        let day = time::local_day(message.sent);
        let day_key = (day.year, day.of_year);
        let new_day = last_day != Some(day_key);
        if new_day {
            if last_day.is_some() {
                push_blank(&mut out);
            }
            let label = time::day_label(now, message.sent);
            let words = format!("── {label} ──");
            push_line(
                &mut out,
                Line::from(Span::styled(
                    text::truncate(&words, width),
                    Style::default().fg(Color::DarkGray),
                )),
                None,
            );
            last_day = Some(day_key);
        }
        if message.kind == MessageKind::System {
            if !new_day && !out.lines.is_empty() {
                push_blank(&mut out);
            }
            push_line(&mut out, continuation_time_line(message), Some(index));
            for mut line in text::message_lines(message, width) {
                line.style = Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC);
                push_line(&mut out, line, Some(index));
            }
            previous = Some(message);
            continue;
        }
        let new_group = new_day || previous.is_none_or(|before| !continues(before, message));
        if new_group {
            if !new_day && !out.lines.is_empty() {
                push_blank(&mut out);
            }
            push_line(&mut out, name_line(message), Some(index));
        } else {
            push_line(&mut out, continuation_time_line(message), Some(index));
        }

        let body = text::message_lines(message, width);
        if body.is_empty() {
            // A plain placeholder until Phase 2 task A draws real attachment and file rows.
            for attachment in &message.attachments {
                push_line(
                    &mut out,
                    Line::from(Span::styled(
                        format!("[attachment: {}]", attachment.name),
                        Style::default().fg(Color::DarkGray),
                    )),
                    Some(index),
                );
            }
        } else {
            for line in body {
                push_line(&mut out, line, Some(index));
            }
        }
        if let Some(line) = crate::ui::picker::reaction_line(&message.reactions, width) {
            push_line(&mut out, line, Some(index));
        }
        previous = Some(message);
    }
    out
}

/// The newest sent message with at least one line inside the viewport, if any.
pub fn visible_newest(
    messages: &[Message],
    width: usize,
    height: usize,
    offset_from_bottom: usize,
    now: i64,
) -> Option<&Message> {
    if width == 0 || height == 0 || messages.is_empty() {
        return None;
    }
    let laid = layout(messages, width, now);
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

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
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
    let laid = layout(&pane.messages, usize::from(inner.width), unix_now());
    let total = laid.lines.len();
    let height = usize::from(inner.height);
    let offset = pane.offset_from_bottom.min(total.saturating_sub(height));
    let end = total.saturating_sub(offset);
    let start = end.saturating_sub(height);
    let selected = app
        .picker
        .selected_message_id(&pane.key)
        .and_then(|id| pane.messages.iter().position(|message| message.id == id));
    for (row, line) in laid.lines[start..end].iter().enumerate() {
        let y = inner.y + row as u16;
        let mut line = line.clone();
        if let Some(index) = selected {
            if laid.line_messages.get(start + row).copied().flatten() == Some(index) {
                line = line.style(Style::default().bg(Color::DarkGray));
            }
        }
        frame.render_widget(
            Paragraph::new(line),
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
pub fn line_count(pane: &OpenConversation, width: usize, now: i64) -> usize {
    layout(&pane.messages, width, now).lines.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{ConversationKind, Key, Network};

    fn day_layout(messages: &[Message], width: usize, now: i64) -> Vec<String> {
        layout(messages, width, now)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn layout_has_a_day_separator_name_time_and_wrapped_body() {
        let sent = 1_700_000_000;
        let messages = vec![Message::plain("1", "Ada", "one two three four", sent, false)];
        let laid = layout(&messages, 8, sent);
        let rendered: Vec<String> = laid.lines.iter().map(ToString::to_string).collect();
        assert_eq!(rendered[0], text::truncate("── Today ──", 8));
        assert!(rendered[1].starts_with("Ada  "), "{:?}", rendered[1]);
        assert!(rendered[1].contains(&time::clock(sent)), "{:?}", rendered[1]);
        assert_eq!(&rendered[2..], &["one two", "three", "four"]);
        assert_eq!(laid.line_messages[0], None);
        assert!(laid.line_messages[1..].iter().all(|index| *index == Some(0)));
    }

    #[test]
    fn consecutive_messages_from_one_sender_share_a_name_line_and_each_shows_its_time() {
        let t = 1_700_000_000;
        let mut first = Message::plain("1", "Ada", "hello", t, false);
        first.sender.id = "ada".into();
        let mut second = Message::plain("2", "Ada", "again", t + 60, false);
        second.sender.id = "ada".into();
        let mut third = Message::plain("3", "Bob", "hi", t + 61, false);
        third.sender.id = "bob".into();
        let messages = vec![first, second, third];
        let rendered = day_layout(&messages, 40, t);
        // Divider, Ada name + time, body, continuation time, body, blank, Bob name + time, body.
        assert_eq!(rendered[0], "── Today ──");
        assert_eq!(rendered[1], format!("Ada  {}", time::clock(t)));
        assert_eq!(rendered[2], "hello");
        assert_eq!(rendered[3], format!("  {}", time::clock(t + 60)));
        assert_eq!(rendered[4], "again");
        assert_eq!(rendered[5], "");
        assert_eq!(rendered[6], format!("Bob  {}", time::clock(t + 61)));
        assert_eq!(rendered[7], "hi");
        assert_eq!(rendered.iter().filter(|line| line.starts_with("Ada")).count(), 1);
    }

    #[test]
    fn a_different_sender_id_splits_the_group_even_with_the_same_display_name() {
        let t = 1_700_000_000;
        let mut first = Message::plain("1", "Ada", "one", t, false);
        first.sender.id = "1".into();
        let mut second = Message::plain("2", "Ada", "two", t + 1, false);
        second.sender.id = "2".into();
        let rendered = day_layout(&[first, second], 40, t);
        assert_eq!(rendered[0], "── Today ──");
        assert_eq!(rendered[1], format!("Ada  {}", time::clock(t)));
        assert_eq!(rendered[2], "one");
        assert_eq!(rendered[3], "");
        assert_eq!(rendered[4], format!("Ada  {}", time::clock(t + 1)));
        assert_eq!(rendered[5], "two");
    }

    #[test]
    fn an_empty_sender_id_falls_back_to_the_display_name() {
        let t = 1_700_000_000;
        let first = Message::plain("1", "Ada", "one", t, false);
        let second = Message::plain("2", "Ada", "two", t + 1, false);
        let rendered = day_layout(&[first, second], 40, t);
        assert_eq!(rendered[1], format!("Ada  {}", time::clock(t)));
        assert_eq!(rendered[2], "one");
        assert!(rendered[3].starts_with("  "));
        assert_eq!(rendered[4], "two");
    }

    #[test]
    fn a_long_gap_starts_a_new_group_at_the_named_boundary() {
        let t = 1_700_000_000;
        let mut first = Message::plain("1", "Ada", "one", t, false);
        first.sender.id = "ada".into();
        let mut same = Message::plain("2", "Ada", "two", t + GROUP_GAP_SECONDS, false);
        same.sender.id = "ada".into();
        let rendered = day_layout(&[first, same], 40, t);
        assert!(rendered[3].starts_with("  "), "{rendered:?}");

        let mut before = Message::plain("1", "Ada", "one", t, false);
        before.sender.id = "ada".into();
        let mut after = Message::plain("2", "Ada", "two", t + GROUP_GAP_SECONDS + 1, false);
        after.sender.id = "ada".into();
        let rendered = day_layout(&[before, after], 40, t);
        assert_eq!(rendered[3], "");
        assert_eq!(rendered[4], format!("Ada  {}", time::clock(t + GROUP_GAP_SECONDS + 1)));
    }

    #[test]
    fn a_day_change_adds_a_separator_and_starts_a_new_group() {
        let t = 1_700_000_000;
        let next = t + 86_400;
        let mut first = Message::plain("1", "Ada", "old", t, false);
        first.sender.id = "ada".into();
        let mut second = Message::plain("2", "Ada", "new", next, false);
        second.sender.id = "ada".into();
        let rendered = day_layout(&[first, second], 40, next);
        assert_eq!(rendered[0], "── Yesterday ──");
        assert_eq!(rendered[1], format!("Ada  {}", time::clock(t)));
        assert_eq!(rendered[2], "old");
        assert_eq!(rendered[3], "");
        assert_eq!(rendered[4], "── Today ──");
        assert_eq!(rendered[5], format!("Ada  {}", time::clock(next)));
        assert_eq!(rendered[6], "new");
    }

    #[test]
    fn visible_newest_skips_failed_and_messages_below_the_fold() {
        let now = 1_700_000_000;
        let first = Message::plain("1", "Ada", "old", now, false);
        let mut second = Message::plain("2", "Ada", "new", now + 60, false);
        second.state = SendState::Failed {
            reason: "webhook".into(),
        };
        // Divider, Ada name, old, continuation time, new -> height 2 shows time and new.
        let messages = vec![first.clone(), second];
        let newest = visible_newest(&messages, 40, 2, 1, now).unwrap();
        assert_eq!(newest.id, "1");

        let mut first = first;
        first.state = SendState::Pending;
        let messages = vec![first];
        assert!(visible_newest(&messages, 40, 2, 0, now).is_none());
    }

    #[test]
    fn visible_newest_counts_separators_names_and_blank_lines() {
        let t = 1_700_000_000;
        let mut first = Message::plain("1", "Ada", "old", t, false);
        first.sender.id = "ada".into();
        let mut second = Message::plain("2", "Bob", "new", t + 60, false);
        second.sender.id = "bob".into();
        let messages = vec![first, second];
        // 0 divider, 1 Ada name, 2 old, 3 blank, 4 Bob name, 5 new.
        let laid = layout(&messages, 40, t);
        assert_eq!(laid.lines.len(), 6);
        assert_eq!(laid.line_messages, vec![None, Some(0), Some(0), None, Some(1), Some(1)]);

        // A one-line window on the blank separator shows no message.
        assert!(visible_newest(&messages, 40, 1, 2, t).is_none());
        // A window on Ada's body returns Ada, not Bob.
        assert_eq!(visible_newest(&messages, 40, 1, 3, t).unwrap().id, "1");
        // A window on Bob's name line belongs to Bob.
        assert_eq!(visible_newest(&messages, 40, 1, 1, t).unwrap().id, "2");
        // A window on the day separator alone shows nothing.
        assert!(visible_newest(&messages, 40, 1, 5, t).is_none());
    }

    #[test]
    fn offset_moves_the_viewport_up_with_group_lines_included() {
        let t = 1_700_000_000;
        let mut messages: Vec<Message> = (0..4)
            .map(|n| {
                let mut m = Message::plain(n.to_string(), "Ada", format!("line {n}"), t + n * 10, false);
                m.sender.id = "ada".into();
                m
            })
            .collect();
        // Divider, name, 4 bodies, 3 continuation times = 9 lines.
        let total = layout(&messages, 40, t).lines.len();
        assert_eq!(total, 9);
        assert_eq!(visible_newest(&messages, 40, 4, 0, t).unwrap().id, "3");
        assert_eq!(visible_newest(&messages, 40, 4, 5, t).unwrap().id, "1");
        messages[1].state = SendState::Failed {
            reason: "webhook".into(),
        };
        assert_eq!(visible_newest(&messages, 40, 4, 5, t).unwrap().id, "0");
    }

    #[test]
    fn line_count_matches_layout_including_separators_names_and_blanks() {
        let t = 1_700_000_000;
        let row = protocol::Conversation::new(
            Key::new(
                &protocol::AccountKey {
                    network: Network::Discord,
                    account: "1".into(),
                },
                "c1",
            ),
            ConversationKind::Direct,
            "Ada",
        );
        let mut first = Message::plain("1", "Ada", "one", t, false);
        first.sender.id = "ada".into();
        let mut second = Message::plain("2", "Bob", "two", t + 86_400, false);
        second.sender.id = "bob".into();
        let pane = OpenConversation {
            key: row.key.clone(),
            row,
            messages: vec![first, second],
            last_read: None,
            older: false,
            newer: false,
            loaded: true,
            loading_newest: false,
            refresh_newest: false,
            loading_older: false,
            offset_from_bottom: 0,
            typists: Vec::new(),
        };
        // Divider, name, body, blank, divider, name, body.
        assert_eq!(line_count(&pane, 40, t + 86_400), 7);
    }
}
