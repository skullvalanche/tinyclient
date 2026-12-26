//! The left rail and the Inbox list.
//!
//! Phase 1 shows the signed-in networks as a read-only rail and the unified Inbox as one
//! selectable list. Phase 2 task D replaces this file's sidebar with Home, Folders, Spaces, the
//! space tree, Threads and Topics, and adds the `Watching.space` and `Watching.people` sources.

use crate::app::{App, Connection};
use crate::text;
use protocol::{AccountStatus, Badge, Conversation, Link, Network};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

/// The network to emphasise: the open conversation's when one is open, otherwise the inbox row
/// under the cursor.
pub fn emphasised_network(app: &App) -> Option<Network> {
    if let Some(open) = &app.open {
        return Some(open.key.network);
    }
    app.inbox
        .rows
        .get(app.inbox.selected)
        .map(|row| row.key.network)
}

fn network_style(app: &App, network: Network, color: Color) -> Style {
    let mut style = Style::default().fg(color);
    if emphasised_network(app) == Some(network) {
        if color == Color::DarkGray {
            style = style.fg(Color::Gray);
        }
        style = style
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }
    style
}

pub fn draw_networks(frame: &mut Frame, app: &App, area: Rect) {
    let block = Block::bordered().title(" Networks ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let mut lines: Vec<Line<'static>> = Vec::new();
    for network in Network::ALL {
        let accounts: Vec<&AccountStatus> = app
            .accounts
            .iter()
            .filter(|account| account.key.network == network)
            .collect();
        if accounts.is_empty() {
            continue;
        }
        let link = app
            .networks
            .iter()
            .find(|status| status.network == network)
            .map_or(Link::SignedOut, |status| status.link);
        let (symbol, color) = match link {
            Link::Connected => ("●", Color::Green),
            Link::Offline => ("○", Color::Yellow),
            Link::Expired => ("✕", Color::Red),
            Link::SignedOut => ("·", Color::DarkGray),
        };
        let attention: u32 = accounts.iter().map(|account| account.attention).sum();
        let mut words = format!("{symbol} {}", network.label());
        if attention > 0 {
            words.push_str(&format!(" {attention}"));
        }
        lines.push(Line::from(Span::styled(
            text::truncate(&words, usize::from(inner.width)),
            network_style(app, network, color),
        )));
    }
    if lines.is_empty() {
        let words = match app.connection {
            Connection::Starting => "starting…",
            Connection::Live { .. } => "no accounts",
            Connection::Reconnecting => "reconnecting…",
            Connection::Failed(_) => "not running",
        };
        lines.push(Line::from(Span::styled(
            text::truncate(words, usize::from(inner.width)),
            Style::default().fg(Color::DarkGray),
        )));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

pub fn draw_inbox(frame: &mut Frame, app: &App, area: Rect) {
    let block = Block::bordered().title(" Inbox ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let height = usize::from(inner.height);
    if app.inbox.rows.is_empty() {
        let words = if app.inbox.loaded {
            "No conversations".to_owned()
        } else {
            match app.connection {
                Connection::Live { .. } => "Loading conversations…".to_owned(),
                Connection::Failed(_) => "No connection".to_owned(),
                _ => "Waiting for chatd…".to_owned(),
            }
        };
        frame.render_widget(
            Paragraph::new(text::truncate(&words, usize::from(inner.width)))
                .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }
    let selected = app.inbox.selected.min(app.inbox.rows.len() - 1);
    let top = app.inbox.scroll.min(app.inbox.rows.len().saturating_sub(1));
    for row in 0..height {
        let index = top + row;
        let Some(conversation) = app.inbox.rows.get(index) else {
            break;
        };
        let line = inbox_line(conversation, usize::from(inner.width));
        let style = row_style(app, conversation, index == selected);
        let y = inner.y + row as u16;
        frame.render_widget(
            Paragraph::new(line).style(style),
            Rect::new(inner.x, y, inner.width, 1),
        );
    }
}

fn row_style(app: &App, conversation: &Conversation, selected: bool) -> Style {
    let open = app.open.as_ref().is_some_and(|pane| pane.key == conversation.key);
    if open {
        Style::default()
            .fg(Color::White)
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD)
    } else if selected && app.open.is_none() {
        Style::default()
            .fg(Color::Black)
            .bg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else if conversation.muted {
        Style::default().fg(Color::DarkGray)
    } else if conversation.badge() != Badge::None {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

fn inbox_line(conversation: &Conversation, width: usize) -> Line<'static> {
    let badge = match conversation.badge() {
        Badge::None => String::new(),
        Badge::Dot => "• ".to_owned(),
        Badge::Count(count) => format!("{count} "),
    };
    let title = if conversation.title.is_empty() {
        "(untitled)"
    } else {
        conversation.title.as_str()
    };
    let mut words = format!("{badge}{title}");
    if !conversation.preview.is_empty() {
        words.push_str(" — ");
        words.push_str(&conversation.preview);
    }
    Line::from(text::truncate(&words, width))
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{AccountKey, ConversationKind, Key};

    fn row(title: &str, unread: u32, preview: &str) -> Conversation {
        let account = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let mut conversation = Conversation::new(
            Key::new(&account, title),
            ConversationKind::Direct,
            title,
        );
        conversation.unread = unread;
        conversation.preview = preview.to_owned();
        conversation
    }

    #[test]
    fn inbox_line_shows_badge_title_and_preview() {
        let conversation = row("Yusuf Demirci", 3, "hello there");
        let line = inbox_line(&conversation, 80);
        assert_eq!(line.to_string(), "3 Yusuf Demirci — hello there");
        assert_eq!(inbox_line(&conversation, 10).to_string(), "3 Yusuf D…");
    }

    #[test]
    fn networks_emphasise_the_highlighted_or_open_conversation() {
        use crate::app::{Msg, OpenConversation};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::time::Instant;

        let mut app = App::new(80, 24);
        let discord = row("General", 0, "");
        let slack_account = AccountKey {
            network: Network::Slack,
            account: "1".into(),
        };
        let slack = Conversation::new(
            Key::new(&slack_account, "c2"),
            ConversationKind::Direct,
            "Slack general",
        );
        app.inbox.rows = vec![discord.clone(), slack.clone()];
        app.inbox.loaded = true;
        app.inbox.selected = 0;
        assert_eq!(emphasised_network(&app), Some(Network::Discord));
        let focused = network_style(&app, Network::Discord, Color::Green);
        let rest = network_style(&app, Network::Slack, Color::Green);
        assert!(focused.add_modifier.contains(Modifier::BOLD));
        assert!(focused.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(focused.bg, Some(Color::DarkGray));
        assert!(!rest.add_modifier.contains(Modifier::BOLD));
        assert_eq!(rest.bg, None);

        let now = Instant::now();
        app.update(
            Msg::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
            now,
        );
        assert_eq!(app.inbox.selected, 1);
        assert_eq!(emphasised_network(&app), Some(Network::Slack));
        assert!(network_style(&app, Network::Slack, Color::Green)
            .add_modifier
            .contains(Modifier::BOLD));
        assert!(!network_style(&app, Network::Discord, Color::Green)
            .add_modifier
            .contains(Modifier::BOLD));

        app.open = Some(OpenConversation {
            key: discord.key.clone(),
            row: discord,
            messages: Vec::new(),
            last_read: None,
            older: false,
            newer: false,
            loaded: false,
            loading_newest: false,
            refresh_newest: false,
            loading_older: false,
            offset_from_bottom: 0,
            typists: Vec::new(),
        });
        assert_eq!(emphasised_network(&app), Some(Network::Discord));
        assert!(network_style(&app, Network::Discord, Color::Green)
            .add_modifier
            .contains(Modifier::BOLD));
        assert!(!network_style(&app, Network::Slack, Color::Green)
            .add_modifier
            .contains(Modifier::BOLD));
    }
}
