//! Browse public channels in a Space (`Request::BrowseChannels`), including channels the user
//! has not joined, with a text filter and paging.

use crate::app::{App, Tag};
use crate::text;
use crate::ui::sidebar::{NavRow, View};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use protocol::{BrowsedChannel, Key, Request};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use std::time::Instant;

pub const BROWSE_LIMIT: u32 = 100;

#[derive(Debug, Default)]
pub struct Browser {
    pub open: bool,
    pub space: Option<Key>,
    pub space_name: String,
    pub query: String,
    pub channels: Vec<BrowsedChannel>,
    pub selected: usize,
    pub scroll: usize,
    pub loading: bool,
    pub loading_more: bool,
    pub cursor: Option<String>,
    pub error: Option<String>,
    pub epoch: u64,
}

pub fn close(app: &mut App) {
    app.browse.open = false;
    app.browse.loading = false;
    app.browse.loading_more = false;
    app.browse.error = None;
    app.browse.channels.clear();
    app.browse.cursor = None;
    app.browse.selected = 0;
    app.browse.scroll = 0;
}

fn browse_space(app: &App) -> Option<(Key, String)> {
    match &app.nav.view {
        View::Tree { space, name } => Some((space.clone(), name.clone())),
        _ => match crate::ui::sidebar::nav_rows(app).get(app.nav.selected) {
            Some(NavRow::Space(space)) => Some((space.key.clone(), space.name.clone())),
            _ => None,
        },
    }
}

/// Opens the channel browser for the Space being viewed or selected.
pub fn open(app: &mut App, _now: Instant) -> bool {
    let Some((space, name)) = browse_space(app) else {
        app.notice = Some("Open a Space first, then press b to browse its channels.".to_owned());
        return true;
    };
    if !app.account_capabilities(&space).browse_channels {
        app.notice = Some(format!(
            "{} can't browse channels from here.",
            space.network.label()
        ));
        return true;
    }
    app.notice = None;
    let epoch = app.browse.epoch.wrapping_add(1);
    app.browse = Browser {
        open: true,
        space: Some(space.clone()),
        space_name: name,
        query: String::new(),
        channels: Vec::new(),
        selected: 0,
        scroll: 0,
        loading: true,
        loading_more: false,
        cursor: None,
        error: None,
        epoch,
    };
    app.ask(
        Tag::BrowseChannels {
            space: space.clone(),
            epoch,
            append: false,
        },
        Request::BrowseChannels {
            space,
            query: String::new(),
            cursor: None,
            limit: BROWSE_LIMIT,
        },
    );
    true
}

fn reload(app: &mut App) {
    let Some(space) = app.browse.space.clone() else {
        return;
    };
    let epoch = app.browse.epoch.wrapping_add(1);
    app.browse.epoch = epoch;
    app.browse.loading = true;
    app.browse.loading_more = false;
    app.browse.error = None;
    app.browse.cursor = None;
    app.browse.channels.clear();
    app.browse.selected = 0;
    app.browse.scroll = 0;
    let query = app.browse.query.clone();
    app.ask(
        Tag::BrowseChannels {
            space: space.clone(),
            epoch,
            append: false,
        },
        Request::BrowseChannels {
            space,
            query,
            cursor: None,
            limit: BROWSE_LIMIT,
        },
    );
}

fn maybe_load_more(app: &mut App) {
    if !app.browse.open
        || app.browse.loading
        || app.browse.loading_more
        || app.browse.cursor.is_none()
        || app.browse.channels.is_empty()
    {
        return;
    }
    if app.browse.selected + 3 < app.browse.channels.len() {
        return;
    }
    let Some(space) = app.browse.space.clone() else {
        return;
    };
    app.browse.loading_more = true;
    let epoch = app.browse.epoch;
    let query = app.browse.query.clone();
    let cursor = app.browse.cursor.clone();
    app.ask(
        Tag::BrowseChannels {
            space: space.clone(),
            epoch,
            append: true,
        },
        Request::BrowseChannels {
            space,
            query,
            cursor,
            limit: BROWSE_LIMIT,
        },
    );
}

pub fn on_page(
    app: &mut App,
    space: &Key,
    epoch: u64,
    append: bool,
    channels: Vec<BrowsedChannel>,
    cursor: Option<String>,
) -> bool {
    if !app.browse.open
        || app.browse.epoch != epoch
        || app.browse.space.as_ref() != Some(space)
    {
        return false;
    }
    if append {
        app.browse.loading_more = false;
        for channel in channels {
            if !app
                .browse
                .channels
                .iter()
                .any(|known| known.key == channel.key)
            {
                app.browse.channels.push(channel);
            }
        }
    } else {
        let anchor = app
            .browse
            .channels
            .get(app.browse.selected)
            .map(|channel| channel.key.clone());
        app.browse.loading = false;
        app.browse.channels = channels;
        app.browse.error = None;
        app.browse.selected = anchor
            .and_then(|key| app.browse.channels.iter().position(|ch| ch.key == key))
            .unwrap_or(0);
        app.browse.scroll = 0;
    }
    app.browse.cursor = cursor;
    clamp_scroll(app);
    maybe_load_more(app);
    true
}

pub fn on_failed(app: &mut App, space: &Key, epoch: u64, append: bool) {
    if !app.browse.open
        || app.browse.epoch != epoch
        || app.browse.space.as_ref() != Some(space)
    {
        return;
    }
    if append {
        app.browse.loading_more = false;
    } else {
        app.browse.loading = false;
        app.browse.error = Some("Could not load channels.".to_owned());
    }
}

fn list_height(app: &App) -> usize {
    let Some(geo) = geometry(app.width, app.height) else {
        return 0;
    };
    usize::from(geo.list.height)
}

fn max_scroll(app: &App) -> usize {
    app.browse.channels.len().saturating_sub(list_height(app))
}

fn clamp_scroll(app: &mut App) {
    if app.browse.channels.is_empty() {
        app.browse.selected = 0;
        app.browse.scroll = 0;
        return;
    }
    if app.browse.selected >= app.browse.channels.len() {
        app.browse.selected = app.browse.channels.len() - 1;
    }
    let height = list_height(app).max(1);
    let max_scroll = app.browse.channels.len().saturating_sub(height);
    app.browse.scroll = app.browse.scroll.min(max_scroll);
    if app.browse.selected < app.browse.scroll {
        app.browse.scroll = app.browse.selected;
    }
    if app.browse.selected >= app.browse.scroll + height {
        app.browse.scroll = app.browse.selected + 1 - height;
    }
}

fn move_selection(app: &mut App, delta: isize) {
    if app.browse.channels.is_empty() {
        app.browse.selected = 0;
        app.browse.scroll = 0;
        return;
    }
    let len = app.browse.channels.len();
    let current = app.browse.selected.min(len - 1);
    app.browse.selected = if delta >= 0 {
        current.saturating_add(delta as usize).min(len - 1)
    } else {
        current.saturating_sub(delta.unsigned_abs())
    };
    clamp_scroll(app);
    maybe_load_more(app);
}

/// Handles one key while the channel browser is open. Returns whether the screen changed.
pub fn handle_key(app: &mut App, key: KeyEvent, now: Instant) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.quit = true;
        return true;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('k') {
        close(app);
        return crate::ui::search::open(app);
    }
    if key.code == KeyCode::Esc {
        close(app);
        return true;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        if key.code == KeyCode::Char('u') && !app.browse.query.is_empty() {
            app.browse.query.clear();
            reload(app);
            return true;
        }
        return false;
    }
    match key.code {
        KeyCode::Char(c) if !c.is_control() => {
            app.browse.query.push(c);
            reload(app);
            true
        }
        KeyCode::Backspace => {
            if app.browse.query.pop().is_some() {
                reload(app);
                true
            } else {
                false
            }
        }
        KeyCode::Up => {
            move_selection(app, -1);
            true
        }
        KeyCode::Down => {
            move_selection(app, 1);
            true
        }
        KeyCode::PageUp => {
            move_selection(app, -8);
            true
        }
        KeyCode::PageDown => {
            move_selection(app, 8);
            true
        }
        KeyCode::Home => {
            move_selection(app, -(app.browse.channels.len() as isize));
            true
        }
        KeyCode::End => {
            move_selection(app, app.browse.channels.len() as isize);
            true
        }
        KeyCode::Enter => activate_selected(app, now),
        _ => false,
    }
}

fn activate_selected(app: &mut App, now: Instant) -> bool {
    let Some(channel) = app
        .browse
        .channels
        .get(app.browse.selected)
        .cloned()
    else {
        return false;
    };
    close(app);
    app.open_browsed_channel(channel, now);
    true
}

#[derive(Debug, Clone, Copy)]
struct Geometry {
    rect: Rect,
    inner: Rect,
    list: Rect,
}

fn rect(width: u16, height: u16) -> Option<Rect> {
    if width < 12 || height < 8 {
        return None;
    }
    let w = width.saturating_sub(4).clamp(12, 84);
    let h = height.saturating_sub(4).clamp(8, 22);
    let x = width.saturating_sub(w) / 2;
    let y = height.saturating_sub(h) / 3;
    Some(Rect::new(x, y, w, h))
}

fn geometry(width: u16, height: u16) -> Option<Geometry> {
    let rect = rect(width, height)?;
    let inner = crate::ui::inner(rect);
    if inner.width == 0 || inner.height < 4 {
        return None;
    }
    let list_h = inner.height.saturating_sub(3);
    let list = Rect::new(inner.x, inner.y + 2, inner.width, list_h);
    Some(Geometry { rect, inner, list })
}

fn rect_has(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x + rect.width
        && row >= rect.y
        && row < rect.y + rect.height
}

pub fn mouse_click(app: &mut App, col: u16, row: u16, now: Instant) -> bool {
    let Some(geo) = geometry(app.width, app.height) else {
        close(app);
        return true;
    };
    if !rect_has(geo.rect, col, row) {
        close(app);
        return true;
    }
    if !rect_has(geo.list, col, row) {
        return false;
    }
    let offset = usize::from(row - geo.list.y);
    let index = app.browse.scroll + offset;
    if index >= app.browse.channels.len() {
        return false;
    }
    app.browse.selected = index;
    clamp_scroll(app);
    activate_selected(app, now)
}

pub fn mouse_wheel(app: &mut App, col: u16, row: u16, delta: isize) -> bool {
    let Some(geo) = geometry(app.width, app.height) else {
        return false;
    };
    if !rect_has(geo.rect, col, row) {
        return false;
    }
    move_selection(app, if delta >= 0 { 1 } else { -1 });
    true
}

fn channel_line(channel: &BrowsedChannel, width: usize, selected: bool) -> Line<'static> {
    let mark = if channel.joined { "✓" } else { "·" };
    let status = if channel.joined { "joined" } else { "not joined" };
    let mut flags = Vec::new();
    if channel.private {
        flags.push("private");
    }
    if channel.archived {
        flags.push("archived");
    }
    let flags = if flags.is_empty() {
        String::new()
    } else {
        format!(" · {}", flags.join(" · "))
    };
    let head = format!("{mark} {} ({status}{flags})", channel.name);
    let topic = if channel.topic.is_empty() {
        String::new()
    } else {
        format!(" — {}", channel.topic)
    };
    let words = text::truncate(&format!("{head}{topic}"), width);
    let style = if selected {
        Style::default()
            .fg(Color::Black)
            .add_modifier(Modifier::BOLD)
    } else if channel.joined {
        Style::default().fg(Color::White)
    } else {
        Style::default().fg(Color::Gray)
    };
    Line::from(Span::styled(words, style))
}

/// Draws the channel browser overlay when it is open.
pub fn draw(frame: &mut Frame, app: &App) {
    if !app.browse.open {
        return;
    }
    let width = frame.area().width;
    let height = frame.area().height;
    let Some(geo) = geometry(width, height) else {
        return;
    };
    let rect = geo.rect;
    let inner = geo.inner;
    frame.render_widget(Clear, rect);
    let title = format!(" Browse channels · {} ", app.browse.space_name);
    let block = Block::bordered()
        .title(text::truncate(&title, usize::from(rect.width.saturating_sub(2)).max(1)))
        .border_style(Style::default().fg(Color::Cyan));
    frame.render_widget(block, rect);
    let width = usize::from(inner.width);
    let input = Line::from(vec![
        Span::styled(
            "> ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(app.browse.query.clone()),
        Span::styled("▌", Style::default().fg(Color::Cyan)),
    ]);
    frame.render_widget(
        Paragraph::new(input),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    if inner.height >= 3 {
        let (status, style) = if let Some(err) = &app.browse.error {
            (err.clone(), Style::default().fg(Color::LightRed))
        } else if app.browse.loading {
            ("Loading channels…".to_owned(), Style::default().fg(Color::DarkGray))
        } else if app.browse.channels.is_empty() {
            let words = if app.browse.query.trim().is_empty() {
                "No channels to show."
            } else {
                "No matching channels."
            };
            (words.to_owned(), Style::default().fg(Color::DarkGray))
        } else {
            let joined = app.browse.channels.iter().filter(|ch| ch.joined).count();
            (
                format!(
                    "{} channels · {joined} joined{}",
                    app.browse.channels.len(),
                    if app.browse.loading_more { " · loading more…" } else { "" }
                ),
                Style::default().fg(Color::DarkGray),
            )
        };
        frame.render_widget(
            Paragraph::new(text::truncate(&status, width)).style(style),
            Rect::new(inner.x, inner.y + 1, inner.width, 1),
        );
    }
    let footer = "↑↓ move  Enter open/preview  type to filter  Esc close";
    frame.render_widget(
        Paragraph::new(text::truncate(footer, width)).style(Style::default().fg(Color::DarkGray)),
        Rect::new(
            inner.x,
            inner.y + inner.height.saturating_sub(1),
            inner.width,
            1,
        ),
    );
    let list_h = usize::from(geo.list.height);
    let selected = if app.browse.channels.is_empty() {
        0
    } else {
        app.browse.selected.min(app.browse.channels.len() - 1)
    };
    let top = app.browse.scroll.min(max_scroll(app));
    for row in 0..list_h {
        let index = top + row;
        let Some(channel) = app.browse.channels.get(index) else {
            break;
        };
        let line = channel_line(channel, width, index == selected);
        frame.render_widget(
            Paragraph::new(line),
            Rect::new(inner.x, geo.list.y + row as u16, inner.width, 1),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Connection;
    use protocol::{AccountKey, AccountStatus, Link, Network};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn account(network: Network) -> AccountStatus {
        AccountStatus {
            key: AccountKey {
                network,
                account: "1".into(),
            },
            name: String::new(),
            link: Link::Connected,
            detail: String::new(),
            me: String::new(),
            attention: 0,
            unread: false,
            reconnecting: false,
            required: String::new(),
            ended_soon_after_sign_in: false,
            avatar: None,
            presence: protocol::Presence::Unknown,
            status: String::new(),
            status_emoji: String::new(),
            status_until: None,
            can: protocol::Capabilities {
                browse_channels: true,
                ..Default::default()
            },
            send_as: Vec::new(),
        }
    }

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

    #[test]
    fn browser_draws_title_filter_and_joined_state_for_each_channel() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Slack)];
        let account_key = app.accounts[0].key.clone();
        let space = Key::new(&account_key, "s1");
        app.nav.view = View::Tree {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        assert!(open(&mut app, now));
        assert!(app
            .drain_requests()
            .iter()
            .any(|ask| matches!(ask.tag, Tag::BrowseChannels { .. })));
        let epoch = app.browse.epoch;
        assert!(on_page(
            &mut app,
            &space,
            epoch,
            false,
            vec![
                BrowsedChannel {
                    key: Key::new(&account_key, "general"),
                    name: "#general".into(),
                    topic: "general chat".into(),
                    members: 5,
                    joined: true,
                    private: false,
                    archived: false,
                },
                BrowsedChannel {
                    key: Key::new(&account_key, "random"),
                    name: "#random".into(),
                    topic: String::new(),
                    members: 2,
                    joined: false,
                    private: false,
                    archived: false,
                },
            ],
            None,
        ));
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let screen = buffer_text(&terminal);
        assert!(screen.contains("Browse channels · Driftwood"), "{screen}");
        assert!(screen.contains("#general (joined)"), "{screen}");
        assert!(screen.contains("#random (not joined)"), "{screen}");
        assert!(screen.contains("2 channels · 1 joined"), "{screen}");

        // Typing filters the query and pressing Enter opens the selected channel.
        app.update(
            crate::app::Msg::Key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
            now,
        );
        assert_eq!(app.browse.query, "r");
        let channels = vec![BrowsedChannel {
            key: Key::new(&account_key, "random"),
            name: "#random".into(),
            topic: String::new(),
            members: 2,
            joined: true,
            private: false,
            archived: false,
        }];
        let epoch = app.browse.epoch;
        on_page(&mut app, &space, epoch, false, channels, None);
        assert!(activate_selected(&mut app, now));
        assert!(app
            .open
            .as_ref()
            .is_some_and(|pane| pane.key.id == "random"));
    }
}
