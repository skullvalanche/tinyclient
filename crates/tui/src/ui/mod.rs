//! Drawing: the layout and the panes. Panes read `App` and draw; they never touch the socket.
//!
//! The network filter bar runs across the top, the inbox list and the message/composer column
//! sit below it, and the status line runs along the bottom. Each pane lives in its own file so
//! Phase 2 tasks can grow it without touching the others.

pub mod attach;
pub mod browse;
pub mod channel;
pub mod composer;
pub mod help;
pub mod messages;
pub mod open;
pub mod picker;
pub mod search;
pub mod settings;
pub mod sidebar;
pub mod signin;
pub mod thread;

use crate::app::{App, Connection, FocusState};
use crate::columns::{self, Columns};
use crate::keys::{KeyContext, ScrollStep};
use crate::text;
use protocol::{Compose, Keychain};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

/// The smallest terminal that can show all three columns and the status line.
pub const MIN_WIDTH: u16 = 48;
pub const MIN_HEIGHT: u16 = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Panes {
    pub bar: Rect,
    pub conversations: Rect,
    pub messages: Rect,
    pub composer: Rect,
    pub thread: Rect,
    pub thread_messages: Rect,
    pub thread_composer: Rect,
    /// The terminal is too narrow for both columns, so the thread takes the conversation's place.
    pub thread_replaces: bool,
    pub status: Rect,
    pub too_small: bool,
}

/// Which column border is under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Divider {
    /// Between the conversation list and the message/composer column.
    Conversations,
    /// Between the conversation and the thread pane.
    Thread,
}

/// The pane rectangles for a terminal of this size with the default column widths. Used by
/// tests and callers without an `App`.
#[allow(dead_code)]
pub fn panes(width: u16, height: u16) -> Panes {
    panes_with(width, height, Columns::default())
}

/// The pane rectangles for the app, using its saved column widths clamped to the terminal.
pub fn panes_for(app: &App) -> Panes {
    panes_with_thread(app.width, app.height, app.columns, app.thread.is_some())
}

/// The pane rectangles for a terminal of this size and a column preference, clamped for the
/// current width. Used both for drawing and for knowing how many lines and rows are on screen
/// (paging, watching, MarkRead, clicks and the wheel).
pub fn panes_with(width: u16, height: u16, columns: Columns) -> Panes {
    panes_with_thread(width, height, columns, false)
}

pub fn panes_with_thread(width: u16, height: u16, columns: Columns, thread_open: bool) -> Panes {
    let full = Rect::new(0, 0, width, height);
    if width < MIN_WIDTH || height < MIN_HEIGHT {
        return Panes {
            bar: full,
            conversations: full,
            messages: full,
            composer: full,
            thread: full,
            thread_messages: full,
            thread_composer: full,
            thread_replaces: false,
            status: full,
            too_small: true,
        };
    }
    let bar = Rect::new(0, 0, width, 1);
    let status = Rect::new(0, height - 1, width, 1);
    let body_height = height - 2;
    let (conversations_w, right_w) = columns::widths(width, columns);
    let conversations = Rect::new(0, bar.bottom(), conversations_w, body_height);
    let right_x = conversations_w;
    let split_vertical = |rect: Rect| -> (Rect, Rect) {
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4), Constraint::Length(6)])
            .split(rect);
        (parts[0], parts[1])
    };
    if !thread_open {
        let right_column = Rect::new(right_x, bar.bottom(), right_w, body_height);
        let (messages, composer) = split_vertical(right_column);
        return Panes {
            bar,
            conversations,
            messages,
            composer,
            thread: Rect::new(right_x + right_w, bar.bottom(), 0, body_height),
            thread_messages: Rect::new(right_x + right_w, bar.bottom(), 0, 0),
            thread_composer: Rect::new(right_x + right_w, bar.bottom(), 0, 0),
            thread_replaces: false,
            status,
            too_small: false,
        };
    }
    let (conversation_w, thread_w, replaces) = columns::thread_split(right_w, columns);
    if replaces {
        let column = Rect::new(right_x, bar.bottom(), thread_w, body_height);
        let (thread_messages, thread_composer) = split_vertical(column);
        return Panes {
            bar,
            conversations,
            messages: Rect::new(right_x, bar.bottom(), 0, 0),
            composer: Rect::new(right_x, bar.bottom(), 0, 0),
            thread: column,
            thread_messages,
            thread_composer,
            thread_replaces: true,
            status,
            too_small: false,
        };
    }
    let conversation_column = Rect::new(right_x, bar.bottom(), conversation_w, body_height);
    let thread_column = Rect::new(right_x + conversation_w, bar.bottom(), thread_w, body_height);
    let (messages, composer) = split_vertical(conversation_column);
    let (thread_messages, thread_composer) = split_vertical(thread_column);
    Panes {
        bar,
        conversations,
        messages,
        composer,
        thread: thread_column,
        thread_messages,
        thread_composer,
        thread_replaces: false,
        status,
        too_small: false,
    }
}

/// The border under a point, when it is on one of the column dividers in the body rows.
pub fn divider_at(panes: &Panes, col: u16, row: u16) -> Option<Divider> {
    if panes.too_small || row >= panes.status.y || row < panes.bar.bottom() {
        return None;
    }
    let second_left = panes.conversations.right().saturating_sub(1);
    let second_right = panes.messages.x;
    if col >= second_left && col <= second_right {
        return Some(Divider::Conversations);
    }
    if panes.thread.width > 0 && !panes.thread_replaces && panes.messages.width > 0 {
        let third_left = panes.messages.right().saturating_sub(1);
        let third_right = panes.thread_messages.x;
        if col >= third_left && col <= third_right {
            return Some(Divider::Thread);
        }
    }
    None
}

/// The inside of a pane's border.
pub fn inner(rect: Rect) -> Rect {
    if rect.width < 2 || rect.height < 2 {
        Rect::new(rect.x, rect.y, 0, 0)
    } else {
        Rect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2)
    }
}

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let panes = panes_for(app);
    if panes.too_small {
        frame.render_widget(
            Paragraph::new(format!(
                "terminal too small (need {} x {})",
                MIN_WIDTH, MIN_HEIGHT
            )),
            area,
        );
        return;
    }
    sidebar::draw_network_bar(frame, app, panes.bar);
    sidebar::draw_inbox(frame, app, panes.conversations);
    if !panes.thread_replaces {
        messages::draw(frame, app, panes.messages);
        composer::draw(frame, app, panes.composer);
    }
    if app.thread.is_some() {
        thread::draw(frame, app, panes.thread_messages, panes.thread_composer);
    }
    draw_status(frame, app, panes.status);
    picker::draw(frame, app, area);
    search::draw(frame, app);
    open::draw(frame, app, area);
    browse::draw(frame, app);
    channel::draw(frame, app);
    help::draw(frame, app);
    attach::draw(frame, app);
}

fn draw_status(frame: &mut Frame, app: &App, area: Rect) {
    let (left, left_style) = connection_words(app);
    let right = right_words(app);
    let mut spans = vec![Span::styled(left, left_style)];
    if !right.0.is_empty() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(right.0, right.1));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().fg(Color::Gray)),
        area,
    );
}

fn connection_words(app: &App) -> (String, Style) {
    if let Some(notice) = &app.notice {
        return (
            text::truncate(notice, usize::from(app.width).max(1)),
            Style::default().fg(Color::LightRed),
        );
    }
    if let Some(note) = &app.status_note {
        return (
            text::truncate(note, usize::from(app.width).max(1)),
            Style::default().fg(Color::Gray),
        );
    }
    let words = match &app.connection {
        Connection::Starting => "Starting…".to_owned(),
        Connection::Reconnecting => "Reconnecting…".to_owned(),
        Connection::Failed(why) => why.words().to_owned(),
        Connection::Live { .. } => keychain_words(&app.keychain).unwrap_or_else(|| "Connected".to_owned()),
    };
    let style = match &app.connection {
        Connection::Failed(_) => Style::default().fg(Color::LightRed),
        Connection::Reconnecting | Connection::Starting => Style::default().fg(Color::Yellow),
        Connection::Live { .. } if app.focus == FocusState::Unfocused => {
            Style::default().fg(Color::DarkGray)
        }
        Connection::Live { .. } => Style::default().fg(Color::Gray),
    };
    (words, style)
}

fn keychain_words(keychain: &Keychain) -> Option<String> {
    if keychain.reading {
        if keychain.waiting.is_some() {
            return Some(if cfg!(target_os = "macos") {
                "Waiting for permission to read your sign-in from the keychain.".to_owned()
            } else if cfg!(windows) {
                "Still reading your sign-in from Credential Manager.".to_owned()
            } else {
                "Waiting for permission to read your sign-in from the system keyring.".to_owned()
            });
        }
        return Some("Reading your sign-ins…".to_owned());
    }
    if !keychain.denied.is_empty() {
        return Some(if cfg!(target_os = "macos") {
            "tinyclient can't read your sign-in from the keychain. You are still signed in.".to_owned()
        } else if cfg!(windows) {
            "tinyclient can't read your sign-in from Credential Manager. You are still signed in.".to_owned()
        } else {
            "tinyclient can't read your sign-in from the system keyring. You are still signed in.".to_owned()
        });
    }
    None
}

pub(crate) fn right_words(app: &App) -> (String, Style) {
    if app.picker.is_open() {
        return (
            app.picker.hint().to_owned(),
            Style::default().fg(Color::DarkGray),
        );
    }
    if let Some(line) = typing_line(app) {
        return (line, Style::default().fg(Color::Cyan));
    }
    let hint = match app.key_context() {
        KeyContext::Inbox if !app.nav.is_inbox() => {
            "j/k move  Enter open  Esc back  I Inbox  n home  f folders  s spaces  b channels  t threads  ? help  q quit"
        }
        KeyContext::Inbox => {
            "j/k move  Enter open  n home  f folders  s spaces  b channels  u unread  Ctrl+K  Option+1-9 filter  Option+0 all  r retry  ? help  q quit"
        }
        KeyContext::Conversation if app.effective_focus_pane() == crate::app::FocusPane::Thread => {
            "j/k scroll  Ctrl+T conversation  Ctrl+K  Ctrl+O emoji  i write  Esc close thread  ? help  q quit"
        }
        KeyContext::Conversation
            if app
                .active_pane()
                .is_some_and(|pane| !pane.row.joined) =>
        {
            "preview (read-only)  J join  Ctrl+K palette  Esc back  ? help  q quit"
        }
        KeyContext::Conversation => {
            "j/k scroll  Ctrl+K  Ctrl+O emoji  Option+1-9 filter  Option+0 all  i write  Esc back  T thread  Ctrl+T switch  ? help  q quit"
        }
        KeyContext::Composer => composer::status_hint(),
        KeyContext::Picker => app.picker.hint(),
    };
    (hint.to_owned(), Style::default().fg(Color::DarkGray))
}

fn typing_line(app: &App) -> Option<String> {
    let open = app.active_pane()?;
    let typists: Vec<_> = open.typists.iter().map(|t| &t.typist).collect();
    if typists.is_empty() {
        return None;
    }
    let activity = |activity| match activity {
        Compose::Typing => "typing…",
        Compose::RecordingVoice => "recording a voice message…",
        Compose::RecordingVideo => "recording a video message…",
        Compose::UploadingPhoto => "uploading a photo…",
        Compose::UploadingVideo => "uploading a video…",
        Compose::UploadingAudio => "uploading audio…",
        Compose::UploadingFile => "uploading a file…",
        Compose::ChoosingSticker => "choosing a sticker…",
        Compose::PlayingGame => "playing a game…",
        Compose::Speaking => "speaking in a call…",
        Compose::Cancel => "typing…",
    };
    let what = activity(typists[0].activity);
    match typists.len() {
        1 => Some(format!("{} is {what}", typists[0].name)),
        2 => Some(format!("{} and {} are {what}", typists[0].name, typists[1].name)),
        n => Some(format!(
            "{} and {} others are {}",
            typists[0].name,
            n - 1,
            what.trim_end_matches('…')
        )),
    }
}

/// Exposed so a caller can describe a selection step in the same words as the key map.
pub fn step_lines(step: ScrollStep, viewport: usize) -> usize {
    match step {
        ScrollStep::Line => 1,
        ScrollStep::HalfPage => (viewport / 2).max(1),
        ScrollStep::Page => viewport.saturating_sub(1).max(1),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Connection, OpenConversation};
    use protocol::{Conversation, ConversationKind, Key, Message, Network};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn sample_app() -> App {
        let account = protocol::AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let row = Conversation::new(
            Key::new(&account, "c1"),
            ConversationKind::Direct,
            "Yusuf Demirci",
        );
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open = Some(OpenConversation {
            key: row.key.clone(),
            row,
            root: None,
            messages: vec![
                Message::plain("m1", "Yusuf", "hello from the test", 1, false),
                Message::plain("m2", "Robin", "hi back", 2, true),
            ],
            last_read: None,
            older: false,
            newer: false,
            loaded: true,
            loading_newest: false,
            refresh_newest: false,
            loading_older: false,
            offset_from_bottom: 0,
            typists: Vec::new(),
        });
        app
    }

    #[test]
    fn layout_puts_each_pane_in_its_place() {
        let panes = panes(80, 24);
        assert!(!panes.too_small);
        assert_eq!(panes.status, Rect::new(0, 23, 80, 1));
        assert_eq!(panes.bar, Rect::new(0, 0, 80, 1));
        assert_eq!(panes.conversations.x, 0);
        assert_eq!(panes.conversations.y, 1);
        assert_eq!(panes.messages.x, panes.conversations.right());
        assert_eq!(panes.messages.right(), 80);
        assert_eq!(panes.composer.y, panes.messages.bottom());
        assert_eq!(panes.composer.right(), 80);
        assert_eq!(panes.messages.height + panes.composer.height, 22);
    }

    #[test]
    fn a_rendered_frame_shows_networks_inbox_messages_composer_and_status() {
        let app = sample_app();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let screen = buffer_text(&terminal);
        assert!(screen.contains("[All]"), "{screen}");
        assert!(screen.contains("no accounts"), "{screen}");
        assert!(screen.contains("Inbox"), "{screen}");
        assert!(screen.contains("Yusuf Demirci"), "{screen}");
        assert!(screen.contains("hello from the test"), "{screen}");
        assert!(screen.contains("hi back"), "{screen}");
        assert!(screen.contains("Composer"), "{screen}");
        assert!(screen.contains("Sending as"), "{screen}");
        assert!(screen.contains("Connected"), "{screen}");
        assert!(screen.contains("Option+1-9 filter"), "{screen}");
        assert!(screen.contains("Option+0 all"), "{screen}");
    }

    #[test]
    fn too_small_terminals_say_so() {
        let app = App::new(30, 8);
        let mut terminal = Terminal::new(TestBackend::new(30, 8)).unwrap();
        terminal.draw(|frame| draw(frame, &app)).unwrap();
        let screen = buffer_text(&terminal);
        assert!(screen.contains("terminal too small"), "{screen}");
    }
}
