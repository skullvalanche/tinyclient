//! Channel actions on the selected inbox row or open conversation: mute/unmute, star/unstar,
//! mark as read and leave. Each is offered only where the desktop offers it: muting on Discord,
//! Slack, Teams, Telegram and Tiny; starring everywhere; marking read for an unread row; and
//! leaving where the desktop allows leaving a conversation.

use crate::app::{App, Tag};
use crate::ui::sidebar::{inbox_rows, nav_rows, InboxRow, NavRow};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use protocol::{
    Capabilities, Conversation, ConversationKind, Key, Network, Notify, Request,
};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Mute,
    Star,
    MarkRead,
    Leave,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaveConfirm {
    pub conversation: Key,
    pub title: String,
    pub network: Network,
}

/// Whether the desktop offers muting this conversation.
pub fn can_mute(row: &Conversation, _can: &Capabilities) -> bool {
    matches!(
        row.key.network,
        Network::Discord | Network::Slack | Network::Teams | Network::Telegram | Network::Tiny
    )
}

/// The desktop's `facts::can_leave`: a group (not on paired Messages), or a Telegram or Slack
/// channel / announcement.
pub fn can_leave(row: &Conversation) -> bool {
    if row.key.network == Network::Messages {
        return false;
    }
    row.kind == ConversationKind::Group
        || (matches!(row.key.network, Network::Telegram | Network::Slack)
            && matches!(
                row.kind,
                ConversationKind::Channel | ConversationKind::Announcement
            ))
}

pub fn offered(row: &Conversation, can: &Capabilities, kind: ActionKind) -> bool {
    match kind {
        ActionKind::Mute => can_mute(row, can),
        ActionKind::Star => true,
        ActionKind::MarkRead => row.unread > 0 || row.mentions > 0,
        ActionKind::Leave => can_leave(row),
    }
}

pub fn label(row: &Conversation, kind: ActionKind) -> &'static str {
    match kind {
        ActionKind::Mute if row.muted => "Unmute notifications",
        ActionKind::Mute => "Mute notifications",
        ActionKind::Star if row.starred => "Unstar conversation",
        ActionKind::Star => "Star conversation",
        ActionKind::MarkRead => "Mark as read",
        ActionKind::Leave if row.kind == ConversationKind::Group => "Leave group",
        ActionKind::Leave => "Leave channel",
    }
}

pub fn keywords(row: &Conversation, kind: ActionKind) -> String {
    let base = match kind {
        ActionKind::Mute => "mute unmute notifications bell quiet",
        ActionKind::Star => "star unstar pin top inbox favorite",
        ActionKind::MarkRead => "mark read unread badge",
        ActionKind::Leave => "leave channel group exit quit",
    };
    format!(
        "{base} {} {}",
        row.title,
        row.key.network.label().to_lowercase()
    )
}

/// The conversation a channel action applies to: the open conversation (or thread), otherwise
/// the selected Inbox or navigation row.
pub fn target_row(app: &App) -> Option<Conversation> {
    if let Some(pane) = app.active_pane() {
        return Some(pane.row.clone());
    }
    if app.nav.is_inbox() {
        match inbox_rows(app).get(app.inbox.selected)? {
            InboxRow::Conversation(row) | InboxRow::App(row) => Some(row.clone()),
            InboxRow::Apps(_) | InboxRow::AppsMore(_) => None,
        }
    } else {
        match nav_rows(app).get(app.nav.selected)? {
            NavRow::Conversation { row, .. } => Some(row.clone()),
            _ => None,
        }
    }
}

pub fn available(app: &App) -> Vec<(ActionKind, Conversation)> {
    let Some(row) = target_row(app) else {
        return Vec::new();
    };
    let can = app.account_capabilities(&row.key);
    [ActionKind::Mute, ActionKind::Star, ActionKind::MarkRead, ActionKind::Leave]
        .into_iter()
        .filter(|kind| offered(&row, &can, *kind))
        .map(|kind| (kind, row.clone()))
        .collect()
}

fn refusal(row: &Conversation, kind: ActionKind) -> String {
    match kind {
        ActionKind::Mute => format!(
            "{} can't change notifications here.",
            row.key.network.label()
        ),
        ActionKind::Star => "This conversation can't be starred here.".to_owned(),
        ActionKind::MarkRead => "This conversation is already read.".to_owned(),
        ActionKind::Leave => format!(
            "{} can't leave this conversation here.",
            row.key.network.label()
        ),
    }
}

/// Runs one channel action on the current target. Leave opens a visible confirmation first.
pub fn perform(app: &mut App, kind: ActionKind, _now: Instant) -> bool {
    let Some(row) = target_row(app) else {
        app.notice = Some("Select a conversation first.".to_owned());
        return true;
    };
    let can = app.account_capabilities(&row.key);
    if !offered(&row, &can, kind) {
        app.notice = Some(refusal(&row, kind));
        return true;
    }
    app.notice = None;
    let key = row.key.clone();
    match kind {
        ActionKind::Mute => {
            let notify = if row.muted {
                Notify::All
            } else {
                Notify::Nothing
            };
            app.queue(
                Tag::ChannelAction {
                    kind,
                    conversation: key.clone(),
                },
                Request::SetMute {
                    conversation: key,
                    notify,
                    until: None,
                },
            );
        }
        ActionKind::Star => {
            app.queue(
                Tag::ChannelAction {
                    kind,
                    conversation: key.clone(),
                },
                Request::Star {
                    conversation: key,
                    starred: !row.starred,
                },
            );
        }
        ActionKind::MarkRead => {
            app.queue(
                Tag::ChannelAction {
                    kind,
                    conversation: key.clone(),
                },
                Request::MarkRead {
                    conversation: key,
                    message_id: String::new(),
                },
            );
        }
        ActionKind::Leave => {
            let title = if row.title.trim().is_empty() {
                row.key.id.clone()
            } else {
                row.title.clone()
            };
            app.leave_confirm = Some(LeaveConfirm {
                conversation: key,
                title,
                network: row.key.network,
            });
        }
    }
    true
}

/// The sentence under a leave confirmation, copied from the desktop confirm.
pub fn leave_body(network: Network) -> &'static str {
    match network {
        Network::Telegram => {
            "You'll stop getting its messages. A public one can be found and joined again. A private one needs someone in it to add you."
        }
        _ => "You'll stop getting its messages. To come back, someone in it has to add you.",
    }
}

pub fn leave_title(confirm: &LeaveConfirm) -> String {
    format!(
        "Leave {} on {}?",
        confirm.title,
        confirm.network.label()
    )
}

/// Handles a key while the leave confirmation is showing. Only y, Y or Enter sends Leave; any
/// other key cancels without sending.
pub fn on_confirm_key(app: &mut App, key: KeyEvent, _now: Instant) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    let Some(confirm) = app.leave_confirm.take() else {
        return false;
    };
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.leave_confirm = Some(confirm);
        app.quit = true;
        return true;
    }
    let yes = matches!(
        key.code,
        KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter
    );
    if !yes {
        return true;
    }
    app.status_note = Some(format!("Leaving {}…", confirm.title));
    app.queue(
        Tag::ChannelAction {
            kind: ActionKind::Leave,
            conversation: confirm.conversation.clone(),
        },
        Request::Leave {
            conversation: confirm.conversation,
            silent: false,
        },
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Connection;
    use protocol::{AccountKey, AccountStatus, Link};

    fn account(network: Network) -> AccountStatus {
        AccountStatus {
            key: AccountKey {
                network,
                account: "1".into(),
            },
            name: "Work".into(),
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
            can: Capabilities {
                max_file_bytes: 10_000_000,
                timed_mute: true,
                ..Capabilities::default()
            },
            send_as: Vec::new(),
        }
    }

    fn row(network: Network, kind: ConversationKind) -> Conversation {
        let key = Key {
            network,
            account: "1".into(),
            id: "c1".into(),
        };
        Conversation::new(key, kind, "General")
    }

    #[test]
    fn offerings_follow_the_desktops_conditions_per_network() {
        let can = Capabilities::default();
        for network in [
            Network::Discord,
            Network::Slack,
            Network::Teams,
            Network::Telegram,
            Network::Tiny,
        ] {
            assert!(can_mute(&row(network, ConversationKind::Channel), &can), "{network:?}");
        }
        for network in [Network::Signal, Network::Messages, Network::Mattermost] {
            assert!(!can_mute(&row(network, ConversationKind::Direct), &can), "{network:?}");
        }
        assert!(can_leave(&row(Network::Discord, ConversationKind::Group)));
        assert!(can_leave(&row(Network::Telegram, ConversationKind::Channel)));
        assert!(can_leave(&row(Network::Slack, ConversationKind::Announcement)));
        assert!(!can_leave(&row(Network::Discord, ConversationKind::Channel)));
        assert!(!can_leave(&row(Network::Slack, ConversationKind::Direct)));
        assert!(!can_leave(&row(Network::Messages, ConversationKind::Group)));

        let mut unread = row(Network::Slack, ConversationKind::Channel);
        unread.unread = 2;
        assert!(offered(&unread, &can, ActionKind::MarkRead));
        assert!(!offered(&row(Network::Slack, ConversationKind::Channel), &can, ActionKind::MarkRead));
        assert!(offered(&row(Network::Signal, ConversationKind::Direct), &can, ActionKind::Star));
    }

    #[test]
    fn actions_on_the_selected_inbox_row_send_only_the_explicit_request() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Slack)];
        let mut channel = row(Network::Slack, ConversationKind::Channel);
        channel.unread = 3;
        app.inbox.rows = vec![channel.clone()];
        app.inbox.loaded = true;
        let _ = app.drain_requests();
        let press = |app: &mut App, key: char| {
            app.update(
                crate::app::Msg::Key(KeyEvent::new(
                    KeyCode::Char(key),
                    if key.is_uppercase() {
                        KeyModifiers::SHIFT
                    } else {
                        KeyModifiers::NONE
                    },
                )),
                now,
            );
        };

        // Nothing is sent until the explicit key is pressed.
        assert!(app.drain_requests().is_empty());

        // Mute: not muted -> Notify::Nothing.
        press(&mut app, 'm');
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::SetMute { conversation, notify: Notify::Nothing, until: None }
                if *conversation == channel.key
        )));
        assert!(asks.iter().all(|ask| !matches!(
            ask.request,
            Request::Send { .. } | Request::MarkRead { .. } | Request::Leave { .. }
        )));
        // Unmute when the row is muted.
        app.inbox.rows[0].muted = true;
        let _ = app.drain_requests();
        press(&mut app, 'm');
        assert!(app.drain_requests().iter().any(|ask| matches!(
            &ask.request,
            Request::SetMute { notify: Notify::All, .. }
        )));
        // Star / unstar.
        app.inbox.rows[0].muted = false;
        let _ = app.drain_requests();
        press(&mut app, '*');
        assert!(app.drain_requests().iter().any(|ask| matches!(
            &ask.request,
            Request::Star { conversation, starred: true } if *conversation == channel.key
        )));
        app.inbox.rows[0].starred = true;
        let _ = app.drain_requests();
        press(&mut app, '*');
        assert!(app.drain_requests().iter().any(|ask| matches!(
            &ask.request,
            Request::Star { starred: false, .. }
        )));
        // Mark as read is explicit and works on an unopened row with an empty message id.
        assert!(app.open.is_none());
        let _ = app.drain_requests();
        press(&mut app, 'M');
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::MarkRead { conversation, message_id }
                if *conversation == channel.key && message_id.is_empty()
        )));
        assert!(asks.iter().all(|ask| !matches!(ask.tag, Tag::MarkRead { .. })));
        assert!(asks.iter().all(|ask| !matches!(ask.request, Request::Send { .. } | Request::Leave { .. })));
        assert!(app.open.is_none(), "marking a row read does not open it");
    }

    #[test]
    fn unsupported_actions_are_refused_without_a_request_and_chatd_words_show() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Signal)];
        let mut direct = row(Network::Signal, ConversationKind::Direct);
        direct.unread = 1;
        app.inbox.rows = vec![direct.clone()];
        app.inbox.loaded = true;
        let _ = app.drain_requests();
        let key = |c: char| {
            crate::app::Msg::Key(KeyEvent::new(
                KeyCode::Char(c),
                if c.is_uppercase() {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                },
            ))
        };
        // Signal does not offer mute or leave here; no request is sent.
        app.update(key('m'), now);
        assert!(app.drain_requests().is_empty());
        assert!(app.notice.as_deref().is_some_and(|w| w.contains("Signal")));
        app.update(key('L'), now);
        assert!(app.leave_confirm.is_none());
        assert!(app.drain_requests().is_empty());
        assert!(app.notice.as_deref().is_some_and(|w| w.contains("Signal")));
        // A chatd refusal on star is shown in chatd's words.
        app.update(key('*'), now);
        let ask = app.drain_requests().pop().expect("star request");
        app.update(
            crate::app::Msg::Answer {
                tag: ask.tag,
                result: Ok(Box::new(protocol::Response::Error {
                    code: protocol::ErrorCode::Refused,
                    detail: "Slack refused that star.".into(),
                })),
            },
            now,
        );
        assert_eq!(app.notice.as_deref(), Some("Slack refused that star."));
    }

    #[test]
    fn palette_offers_only_available_channel_actions_and_runs_them() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Telegram)];
        let mut channel = row(Network::Telegram, ConversationKind::Channel);
        channel.title = "News".into();
        channel.unread = 1;
        app.inbox.rows = vec![channel.clone()];
        app.inbox.loaded = true;
        let labels: Vec<String> = crate::ui::search::commands(&app)
            .into_iter()
            .map(|entry| entry.label)
            .collect();
        assert!(labels.contains(&"Mute notifications".to_owned()), "{labels:?}");
        assert!(labels.contains(&"Star conversation".to_owned()), "{labels:?}");
        assert!(labels.contains(&"Mark as read".to_owned()), "{labels:?}");
        assert!(labels.contains(&"Leave channel".to_owned()), "{labels:?}");
        // A read direct chat on Signal offers only star (not mute, mark read or leave).
        let mut signal = App::new(80, 24);
        signal.connection = Connection::Live { started: 1 };
        signal.accounts = vec![account(Network::Signal)];
        signal.inbox.rows = vec![row(Network::Signal, ConversationKind::Direct)];
        signal.inbox.loaded = true;
        let labels: Vec<String> = crate::ui::search::commands(&signal)
            .into_iter()
            .map(|entry| entry.label)
            .collect();
        assert!(!labels.contains(&"Mute notifications".to_owned()), "{labels:?}");
        assert!(!labels.contains(&"Mark as read".to_owned()), "{labels:?}");
        assert!(labels.contains(&"Star conversation".to_owned()));

        // Choosing Leave from the palette opens the confirmation and sends nothing yet.
        crate::ui::search::open(&mut app);
        let entries = app.search.entries(&app);
        let index = entries
            .iter()
            .position(|entry| matches!(
                entry,
                crate::ui::search::Entry::Command(command)
                    if command.label == "Leave channel"
            ))
            .expect("leave command");
        app.search.selected = index;
        app.update(
            crate::app::Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert!(!app.search.open);
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::Leave { .. })));
        let confirm = app.leave_confirm.clone().expect("leave confirmation");
        assert_eq!(
            leave_title(&confirm),
            "Leave News on Telegram?"
        );
        app.update(
            crate::app::Msg::Key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            now,
        );
        assert!(app.drain_requests().iter().any(|ask| matches!(
            &ask.request,
            Request::Leave { conversation, silent: false } if *conversation == channel.key
        )));
    }

    #[test]
    fn leave_needs_the_explicit_confirmation_and_shows_channel_and_network() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Discord)];
        let mut group = row(Network::Discord, ConversationKind::Group);
        group.title = "Lunch crew".into();
        app.inbox.rows = vec![group.clone()];
        app.inbox.loaded = true;
        let _ = app.drain_requests();

        assert!(perform(&mut app, ActionKind::Leave, now));
        assert!(app.drain_requests().is_empty(), "opening confirm sends nothing");
        let confirm = app.leave_confirm.clone().expect("confirmation");
        assert_eq!(leave_title(&confirm), "Leave Lunch crew on Discord?");
        app.update(
            crate::app::Msg::Key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)),
            now,
        );
        assert!(app.leave_confirm.is_none());
        assert!(app.drain_requests().is_empty());
        // Esc also cancels.
        perform(&mut app, ActionKind::Leave, now);
        app.update(
            crate::app::Msg::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );
        assert!(app.leave_confirm.is_none());
        assert!(app.drain_requests().is_empty());
        // Ctrl+C still quits while the confirmation is showing.
        perform(&mut app, ActionKind::Leave, now);
        app.update(
            crate::app::Msg::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
            )),
            now,
        );
        assert!(app.quit);
        assert!(app.drain_requests().is_empty());
        app.quit = false;
        // Enter confirms and sends Request::Leave for that conversation.
        perform(&mut app, ActionKind::Leave, now);
        app.update(
            crate::app::Msg::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert!(app.leave_confirm.is_none());
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Leave { conversation, silent: false } if *conversation == group.key
        )));
    }

    #[test]
    fn leave_confirmation_draws_the_channel_and_network() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Slack)];
        let mut channel = row(Network::Slack, ConversationKind::Channel);
        channel.title = "design".into();
        app.inbox.rows = vec![channel];
        app.inbox.loaded = true;
        perform(&mut app, ActionKind::Leave, now);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let screen: String = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("Leave design on Slack?"), "{screen}");
        assert!(screen.contains("Press y or Enter to confirm"), "{screen}");
    }
}
