//! The command palette and message search (`Ctrl+K`).
//!
//! One overlay holds commands, conversations and channels across all networks (`Find`), people
//! (`People`, with an explicit confirmation before a real `StartDirect`), and message search
//! results (`SearchMessages`, plus `SearchNetwork` on Enter in message-search mode). A chosen
//! message hit opens its conversation around the message (`Page::Around`). Searches are debounced
//! through `App::next_deadline`, never polled.

use crate::app::{App, OpenConversation, Tag};
use crate::text;
use crate::ui;
use crate::ui::messages;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use protocol::{
    Badge, Conversation, ConversationKind, Key, Message, MessageHit, Network, Page, Person,
    Request, SearchFilters, PAGE_LIMIT, SEARCH_MIN_CHARS,
};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Typing pause before `Find`, `People` and local `SearchMessages` go out.
pub const DEBOUNCE: Duration = Duration::from_millis(250);
const FIND_LIMIT: u32 = 80;
const PEOPLE_LIMIT: u32 = 20;
const HITS_LIMIT: u32 = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Commands, conversations, people and cached message hits together.
    #[default]
    All,
    /// Message search only; Enter asks the networks (`SearchNetwork`).
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    ShowNetwork(Option<Network>),
    BrowseHome,
    BrowseFolders,
    BrowseSpaces,
    BrowseThreads,
    BrowseChannels,
    ToggleInboxFilter,
    NextUnread,
    SearchMessages,
    ChannelAction(crate::channel::ActionKind),
    AttachFile,
    InsertPathText,
    Quit,
}

/// One entry per command. Adding a command is one entry here plus its arm when it runs.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub keywords: &'static str,
    pub command: Command,
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        id: "filter-all",
        label: "Show all networks",
        keywords: "network filter inbox all",
        command: Command::ShowNetwork(None),
    },
    CommandSpec {
        id: "browse-home",
        label: "Browse Home",
        keywords: "home network channels browse all",
        command: Command::BrowseHome,
    },
    CommandSpec {
        id: "browse-folders",
        label: "Browse Folders",
        keywords: "folders browse channels",
        command: Command::BrowseFolders,
    },
    CommandSpec {
        id: "browse-spaces",
        label: "Browse Spaces",
        keywords: "spaces servers browse channels",
        command: Command::BrowseSpaces,
    },
    CommandSpec {
        id: "browse-threads",
        label: "Browse Threads",
        keywords: "threads browse space",
        command: Command::BrowseThreads,
    },
    CommandSpec {
        id: "browse-channels",
        label: "Browse channels",
        keywords: "channels browse public unjoined space all",
        command: Command::BrowseChannels,
    },
    CommandSpec {
        id: "toggle-unread",
        label: "Toggle Unread filter",
        keywords: "inbox unread all filter toggle",
        command: Command::ToggleInboxFilter,
    },
    CommandSpec {
        id: "next-unread",
        label: "Jump to next unread",
        keywords: "unread next conversation",
        command: Command::NextUnread,
    },
    CommandSpec {
        id: "search-messages",
        label: "Search messages",
        keywords: "message search find text",
        command: Command::SearchMessages,
    },
    CommandSpec {
        id: "quit",
        label: "Quit",
        keywords: "exit close app",
        command: Command::Quit,
    },
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandEntry {
    pub label: String,
    pub context: String,
    pub keywords: String,
    pub command: Command,
}

fn command_entry(spec: &CommandSpec) -> CommandEntry {
    debug_assert!(!spec.id.is_empty());
    CommandEntry {
        label: spec.label.to_owned(),
        context: "Command".to_owned(),
        keywords: spec.keywords.to_owned(),
        command: spec.command,
    }
}

/// All runnable commands, including one network command per signed-in network. Both these and
/// Option+number call `App::set_inbox_filter`, so they share the one inbox network filter.
pub fn commands(app: &App) -> Vec<CommandEntry> {
    let mut list = Vec::new();
    if let Some(first) = COMMANDS.first() {
        list.push(command_entry(first));
    }
    for (network, number) in app.numbered_networks() {
        list.push(CommandEntry {
            label: format!("Show {} ({number})", network.label()),
            context: "Command".to_owned(),
            keywords: format!("network filter {}", network.label().to_lowercase()),
            command: Command::ShowNetwork(Some(network)),
        });
    }
    for spec in COMMANDS.iter().skip(1) {
        if spec.command == Command::Quit {
            for (kind, row) in crate::channel::available(app) {
                list.push(CommandEntry {
                    label: crate::channel::label(&row, kind).to_owned(),
                    context: "Command".to_owned(),
                    keywords: crate::channel::keywords(&row, kind),
                    command: Command::ChannelAction(kind),
                });
            }
            if app.can_open_attach_prompt(false) {
                list.push(CommandEntry {
                    label: "Attach file…".to_owned(),
                    context: "Command".to_owned(),
                    keywords: "attach file image path upload paste".to_owned(),
                    command: Command::AttachFile,
                });
            }
            if app.can_open_attach_prompt(true) {
                list.push(CommandEntry {
                    label: "Insert path as text…".to_owned(),
                    context: "Command".to_owned(),
                    keywords: "path text insert paste keep as text".to_owned(),
                    command: Command::InsertPathText,
                });
            }
        }
        list.push(command_entry(spec));
    }
    list
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Entry {
    Command(CommandEntry),
    Conversation(Conversation),
    Person {
        person: Person,
        existing: Option<Conversation>,
    },
    Hit {
        hit: MessageHit,
        remote: bool,
    },
}

impl Entry {
    fn section(&self, mode: Mode) -> &'static str {
        match self {
            Entry::Command(_) => "Commands",
            Entry::Conversation(_) => "Conversations",
            Entry::Person { .. } => "People",
            Entry::Hit { remote: false, .. } => match mode {
                Mode::All => "Messages",
                Mode::Messages => "Cached messages",
            },
            Entry::Hit { remote: true, .. } => "Network results",
        }
    }
}

#[derive(Debug, Default)]
pub struct Palette {
    pub open: bool,
    pub mode: Mode,
    pub query: String,
    pub selected: usize,
    pub scroll: usize,
    pub conversations: Vec<Conversation>,
    pub people: Vec<Person>,
    pub local_hits: Vec<MessageHit>,
    pub remote_hits: Vec<MessageHit>,
    pub remote_note: Option<String>,
    /// A person selected for a new direct conversation; a second, clearly labelled Enter confirms.
    pub confirm: Option<Person>,
    find_seq: u64,
    people_seq: u64,
    search_seq: u64,
    network_seq: u64,
    find_loading: bool,
    people_loading: bool,
    search_loading: bool,
    network_loading: bool,
    due: Option<Instant>,
}

impl Palette {
    fn loading_any(&self) -> bool {
        self.find_loading || self.people_loading || self.search_loading || self.network_loading
    }

    fn bump_seqs(&mut self) {
        self.find_seq = self.find_seq.wrapping_add(1);
        self.people_seq = self.people_seq.wrapping_add(1);
        self.search_seq = self.search_seq.wrapping_add(1);
        self.network_seq = self.network_seq.wrapping_add(1);
    }

    fn clear_results(&mut self) {
        self.conversations.clear();
        self.people.clear();
        self.local_hits.clear();
        self.remote_hits.clear();
        self.remote_note = None;
        self.find_loading = false;
        self.people_loading = false;
        self.search_loading = false;
        self.network_loading = false;
    }

    fn existing_direct(&self, app: &App, person: &Person) -> Option<Conversation> {
        let matches = |row: &Conversation| {
            row.kind == ConversationKind::Direct
                && row.peer.as_deref() == Some(person.key.id.as_str())
                && row.key.network == person.key.network
                && row.key.account == person.key.account
        };
        app.inbox
            .rows
            .iter()
            .find(|row| matches(row))
            .cloned()
            .or_else(|| {
                app.open
                    .as_ref()
                    .map(|open| &open.row)
                    .filter(|row| matches(row))
                    .cloned()
            })
            .or_else(|| self.conversations.iter().find(|row| matches(row)).cloned())
    }

    /// The rows the palette currently shows, in order, with sections implied by each entry.
    pub fn entries(&self, app: &App) -> Vec<Entry> {
        let query = self.query.trim();
        let mut out = Vec::new();
        match self.mode {
            Mode::All => {
                let matching_commands: Vec<CommandEntry> = commands(app)
                    .into_iter()
                    .filter(|entry| {
                        matches_query(&format!("{} {}", entry.label, entry.keywords), query)
                    })
                    .collect();
                let has_search_command = matching_commands
                    .iter()
                    .any(|entry| entry.command == Command::SearchMessages);
                for command in matching_commands {
                    out.push(Entry::Command(command));
                }
                for row in &self.conversations {
                    out.push(Entry::Conversation(row.clone()));
                }
                for person in &self.people {
                    if person.bot {
                        continue;
                    }
                    let existing = self.existing_direct(app, person);
                    out.push(Entry::Person {
                        person: person.clone(),
                        existing,
                    });
                }
                for hit in &self.local_hits {
                    out.push(Entry::Hit {
                        hit: hit.clone(),
                        remote: false,
                    });
                }
                if !query.is_empty() && !has_search_command {
                    out.push(Entry::Command(CommandEntry {
                        label: format!("Search messages for “{query}”"),
                        context: "Enter to search messages".to_owned(),
                        keywords: String::new(),
                        command: Command::SearchMessages,
                    }));
                }
            }
            Mode::Messages => {
                let mut seen = HashSet::new();
                for hit in &self.local_hits {
                    seen.insert((hit.conversation.clone(), hit.message_id.clone()));
                    out.push(Entry::Hit {
                        hit: hit.clone(),
                        remote: false,
                    });
                }
                for hit in &self.remote_hits {
                    if seen.insert((hit.conversation.clone(), hit.message_id.clone())) {
                        out.push(Entry::Hit {
                            hit: hit.clone(),
                            remote: true,
                        });
                    }
                }
            }
        }
        out
    }
}

fn matches_query(haystack: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let haystack = haystack.to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(word))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

/// Opens the palette fresh and asks for recent conversations across all networks at once.
pub fn open(app: &mut App) -> bool {
    app.search.open = true;
    app.search.mode = Mode::All;
    app.search.query.clear();
    app.search.selected = 0;
    app.search.scroll = 0;
    app.search.confirm = None;
    app.search.due = None;
    app.search.clear_results();
    app.search.bump_seqs();
    let seq = app.search.find_seq;
    app.search.find_loading = true;
    app.ask(
        Tag::Find { seq },
        Request::Find {
            network: None,
            query: String::new(),
            limit: FIND_LIMIT,
        },
    );
    true
}

pub fn close(app: &mut App) {
    app.search.open = false;
    app.search.due = None;
    app.search.confirm = None;
    app.search.clear_results();
    app.search.bump_seqs();
}

pub fn next_deadline(app: &App) -> Option<Instant> {
    if app.search.open {
        app.search.due
    } else {
        None
    }
}

/// Fires the debounced searches when their pause is over.
pub fn tick(app: &mut App, now: Instant) -> bool {
    if !app.search.open {
        return false;
    }
    if !app.search.due.is_some_and(|due| due <= now) {
        return false;
    }
    app.search.due = None;
    let mode = app.search.mode;
    let query = app.search.query.trim().to_owned();
    match mode {
        Mode::All => {
            let seq = app.search.find_seq;
            app.search.find_loading = true;
            app.ask(
                Tag::Find { seq },
                Request::Find {
                    network: None,
                    query: query.clone(),
                    limit: FIND_LIMIT,
                },
            );
            if query.chars().count() >= SEARCH_MIN_CHARS {
                let seq = app.search.people_seq;
                app.search.people_loading = true;
                app.ask(
                    Tag::People { seq },
                    Request::People {
                        network: None,
                        relation: None,
                        query: Some(query.clone()),
                        offset: 0,
                        limit: PEOPLE_LIMIT,
                    },
                );
            }
            if !query.is_empty() {
                let seq = app.search.search_seq;
                app.search.search_loading = true;
                app.ask(
                    Tag::Search {
                        seq,
                        network: false,
                    },
                    Request::SearchMessages {
                        home: None,
                        conversation: None,
                        network: None,
                        space: None,
                        query,
                        limit: HITS_LIMIT,
                    },
                );
            }
        }
        Mode::Messages => {
            if !query.is_empty() {
                let seq = app.search.search_seq;
                app.search.search_loading = true;
                app.ask(
                    Tag::Search {
                        seq,
                        network: false,
                    },
                    Request::SearchMessages {
                        home: None,
                        conversation: None,
                        network: None,
                        space: None,
                        query,
                        limit: HITS_LIMIT,
                    },
                );
                run_network_search(app);
            }
        }
    }
    true
    // The deadline was pending, so the loading line may have changed.
}

fn run_network_search(app: &mut App) -> bool {
    let query = app.search.query.trim().to_owned();
    if query.is_empty() {
        return false;
    }
    app.search.network_seq = app.search.network_seq.wrapping_add(1);
    let seq = app.search.network_seq;
    app.search.network_loading = true;
    app.search.remote_hits.clear();
    app.search.remote_note = None;
    app.ask(
        Tag::Search { seq, network: true },
        Request::SearchNetwork {
            conversation: None,
            space: None,
            account: None,
            network: None,
            query,
            filters: SearchFilters::default(),
            cursor: None,
            home: false,
        },
    );
    true
}

fn edit_query(app: &mut App, now: Instant) -> bool {
    app.search.confirm = None;
    app.search.selected = 0;
    app.search.scroll = 0;
    app.search.clear_results();
    app.search.bump_seqs();
    app.search.due = Some(now + DEBOUNCE);
    true
}

/// Handles one key while the palette is open. Returns whether the screen changed.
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
        return true;
    }
    if key.code == KeyCode::Esc {
        if app.search.confirm.take().is_some() {
            return true;
        }
        close(app);
        return true;
    }
    if app.search.confirm.is_some() {
        if key.code == KeyCode::Enter {
            if let Some(person) = app.search.confirm.take() {
                close(app);
                app.ask(
                    Tag::StartDirect {
                        person: person.key.clone(),
                    },
                    Request::StartDirect { person: person.key },
                );
                return true;
            }
        }
        // Any other key cancels the confirmation and continues as normal editing/navigation.
        app.search.confirm = None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('u') => {
                if !app.search.query.is_empty() {
                    app.search.query.clear();
                    return edit_query(app, now);
                }
                return true;
            }
            KeyCode::Char('n') => {
                move_selection(app, 1);
                return true;
            }
            KeyCode::Char('p') => {
                move_selection(app, -1);
                return true;
            }
            _ => return false,
        }
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return false;
    }
    match key.code {
        KeyCode::Char(c) if !c.is_control() => {
            app.search.query.push(c);
            edit_query(app, now)
        }
        KeyCode::Backspace => {
            if app.search.query.pop().is_some() {
                edit_query(app, now)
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
        KeyCode::Enter => pick(app, now),
        _ => false,
    }
}

fn move_selection(app: &mut App, delta: isize) {
    let entries = app.search.entries(app);
    if entries.is_empty() {
        app.search.selected = 0;
        app.search.scroll = 0;
        return;
    }
    let last = entries.len() - 1;
    let current = app.search.selected.min(last);
    app.search.selected = if delta >= 0 {
        current.saturating_add(delta as usize).min(last)
    } else {
        current.saturating_sub(delta.unsigned_abs())
    };
    let display = display_rows(&entries, app.search.mode);
    if let Some(row) = display
        .iter()
        .position(|row| matches!(row, DisplayRow::Entry(index) if *index == app.search.selected))
    {
        let list_h = list_height(app);
        if list_h == 0 {
            app.search.scroll = 0;
        } else {
            let mut top = app.search.scroll.min(display.len().saturating_sub(list_h));
            if row < top {
                top = row;
            }
            if row >= top + list_h {
                top = row + 1 - list_h;
            }
            app.search.scroll = top;
        }
    }
}

fn clamp_selection(app: &mut App) {
    let entries = app.search.entries(app);
    if entries.is_empty() {
        app.search.selected = 0;
        app.search.scroll = 0;
    } else if app.search.selected >= entries.len() {
        app.search.selected = entries.len() - 1;
    }
}

fn pick(app: &mut App, now: Instant) -> bool {
    let entries = app.search.entries(app);
    if entries.is_empty() {
        if app.search.mode == Mode::Messages && !app.search.query.trim().is_empty() {
            return run_network_search(app);
        }
        return false;
    }
    let index = app.search.selected.min(entries.len() - 1);
    match entries[index].clone() {
        Entry::Command(entry) => match entry.command {
            Command::ShowNetwork(network) => {
                let _ = app.set_inbox_filter(network, now);
                close(app);
                true
            }
            Command::BrowseHome => {
                close(app);
                let _ = app.nav_browse_home(now);
                true
            }
            Command::BrowseFolders => {
                close(app);
                let _ = app.nav_browse_folders(now);
                true
            }
            Command::BrowseSpaces => {
                close(app);
                let _ = app.nav_browse_spaces(now);
                true
            }
            Command::BrowseThreads => {
                close(app);
                let _ = app.nav_browse_threads(now);
                true
            }
            Command::BrowseChannels => {
                close(app);
                let _ = crate::ui::browse::open(app, now);
                true
            }
            Command::ToggleInboxFilter => {
                close(app);
                let _ = app.toggle_inbox_filter(now);
                true
            }
            Command::NextUnread => {
                close(app);
                let went = next_unread(app, now);
                if !went {
                    app.notice = Some("No unread conversations.".to_owned());
                }
                true
            }
            Command::SearchMessages => enter_messages_mode(app, now),
            Command::ChannelAction(kind) => {
                close(app);
                crate::channel::perform(app, kind, now)
            }
            Command::AttachFile => {
                close(app);
                app.open_attach_prompt(false, now)
            }
            Command::InsertPathText => {
                close(app);
                app.open_attach_prompt(true, now)
            }
            Command::Quit => {
                close(app);
                app.quit = true;
                true
            }
        },
        Entry::Conversation(row) => {
            close(app);
            app.open_key(row.key.clone(), now);
            true
        }
        Entry::Person { person, existing } => {
            if let Some(row) = existing {
                close(app);
                app.open_key(row.key.clone(), now);
                true
            } else {
                app.search.confirm = Some(person);
                true
            }
        }
        Entry::Hit { hit, .. } => {
            close(app);
            open_hit(app, hit, now);
            true
        }
    }
}

fn enter_messages_mode(app: &mut App, now: Instant) -> bool {
    app.search.mode = Mode::Messages;
    app.search.selected = 0;
    app.search.scroll = 0;
    app.search.clear_results();
    app.search.bump_seqs();
    if app.search.query.trim().is_empty() {
        app.search.due = None;
    } else {
        app.search.due = Some(now + DEBOUNCE);
    }
    true
}

fn next_unread(app: &mut App, now: Instant) -> bool {
    let len = app.inbox.rows.len();
    if len == 0 {
        return false;
    }
    let current = app.inbox.selected.min(len - 1);
    for step in 1..=len {
        let index = (current + step) % len;
        if app.inbox.rows[index].badge() != Badge::None {
            let row = app.inbox.rows[index].clone();
            app.select_inbox_to(index, now);
            app.open_key(row.key, now);
            return true;
        }
    }
    false
}

fn open_hit(app: &mut App, hit: MessageHit, now: Instant) -> bool {
    let key = hit.conversation.clone();
    let same_open = app.open.as_ref().is_some_and(|open| open.key == key);
    if same_open {
        if let Some(open) = &app.open {
            if open.loaded
                && open
                    .messages
                    .iter()
                    .any(|message| message.id == hit.message_id)
            {
                return jump_to_loaded(app, &hit.message_id);
            }
        }
    }
    if !same_open {
        app.open_key(key.clone(), now);
    } else if let Some(open) = &mut app.open {
        open.loading_newest = true;
        open.refresh_newest = false;
    }
    app.ask(
        Tag::MessagesAround {
            key: key.clone(),
            message_id: hit.message_id.clone(),
        },
        Request::Messages {
            conversation: key,
            page: Page::Around { id: hit.message_id },
            limit: PAGE_LIMIT,
        },
    );
    true
}

fn target_offset(pane: &OpenConversation, width: usize, height: usize, message_id: &str) -> usize {
    let laid = messages::layout(&pane.messages, width, unix_now());
    let total = laid.lines.len();
    let height = height.max(1);
    let Some(line) = laid
        .line_messages
        .iter()
        .position(|index| index.is_some_and(|index| pane.messages[index].id == message_id))
    else {
        return 0;
    };
    let top = line
        .saturating_sub(height / 2)
        .min(total.saturating_sub(height));
    total.saturating_sub(top + height)
}

fn jump_to_loaded(app: &mut App, message_id: &str) -> bool {
    let (width, height) = pane_dims(app);
    let Some(open) = &mut app.open else {
        return false;
    };
    let before = open.offset_from_bottom;
    open.offset_from_bottom = target_offset(open, width, height, message_id);
    open.offset_from_bottom != before
}

fn pane_dims(app: &App) -> (usize, usize) {
    let panes = ui::panes_for(app);
    if panes.too_small {
        return (1, 1);
    }
    let inner = ui::inner(panes.messages);
    (
        usize::from(inner.width).max(1),
        usize::from(inner.height).max(1),
    )
}

pub fn on_find(app: &mut App, seq: u64, conversations: Vec<Conversation>) -> bool {
    if !app.search.open || seq != app.search.find_seq {
        return false;
    }
    app.search.conversations = conversations;
    app.search.find_loading = false;
    clamp_selection(app);
    true
}

pub fn on_people(app: &mut App, seq: u64, people: Vec<Person>) -> bool {
    if !app.search.open || seq != app.search.people_seq {
        return false;
    }
    app.search.people = people;
    app.search.people_loading = false;
    clamp_selection(app);
    true
}

pub fn on_search(
    app: &mut App,
    seq: u64,
    remote: bool,
    hits: Vec<MessageHit>,
    not_searched: Vec<Network>,
    total: Option<u32>,
) -> bool {
    if !app.search.open {
        return false;
    }
    if remote {
        if seq != app.search.network_seq {
            return false;
        }
        app.search.remote_hits = hits;
        app.search.network_loading = false;
        app.search.remote_note = if !not_searched.is_empty() {
            Some(format!(
                "Not searched: {}",
                not_searched
                    .iter()
                    .map(|network| network.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        } else {
            total.map(|total| format!("{total} found in networks"))
        };
    } else {
        if seq != app.search.search_seq {
            return false;
        }
        app.search.local_hits = hits;
        app.search.search_loading = false;
    }
    clamp_selection(app);
    true
}

pub fn on_started(app: &mut App, conversation: Conversation, now: Instant) -> bool {
    close(app);
    app.open_key(conversation.key.clone(), now);
    true
}

pub fn on_around(
    app: &mut App,
    key: Key,
    message_id: String,
    page: Vec<Message>,
    last_read: Option<String>,
    older: bool,
    newer: bool,
) -> bool {
    let (width, height) = pane_dims(app);
    let outcome = {
        let Some(open) = &mut app.open else {
            return false;
        };
        if open.key != key {
            return false;
        }
        if page.is_empty() {
            open.loading_newest = false;
            open.refresh_newest = false;
            return false;
        }
        let held = std::mem::take(&mut open.messages);
        let Some(merged) = crate::message_merge::merge(
            held,
            open.older,
            open.newer,
            &Page::Around {
                id: message_id.clone(),
            },
            page,
            older,
            newer,
        ) else {
            open.loading_newest = false;
            open.refresh_newest = false;
            return false;
        };
        open.messages = merged.messages;
        if last_read.is_some() {
            open.last_read = last_read;
        }
        open.loaded = true;
        open.older = merged.older;
        open.newer = merged.newer;
        open.loading_newest = false;
        let ask_again = open.refresh_newest;
        open.refresh_newest = false;
        if ask_again {
            open.loading_newest = true;
        }
        open.offset_from_bottom = target_offset(open, width, height, &message_id);
        Some((ask_again, merged.replaced))
    };
    let Some((ask_again, replaced)) = outcome else {
        return false;
    };
    app.remap_message_references(&key, &replaced);
    if ask_again {
        app.ask(
            Tag::MessagesNewest { key: key.clone() },
            Request::Messages {
                conversation: key,
                page: Page::Newest,
                limit: PAGE_LIMIT,
            },
        );
    }
    true
}

pub fn on_failed(app: &mut App, tag: &Tag) {
    match tag {
        Tag::Find { .. } => app.search.find_loading = false,
        Tag::People { .. } => app.search.people_loading = false,
        Tag::Search { network: false, .. } => app.search.search_loading = false,
        Tag::Search { network: true, .. } => app.search.network_loading = false,
        Tag::StartDirect { .. } => app.search.confirm = None,
        Tag::MessagesAround { key, .. } => {
            if let Some(open) = &mut app.open {
                if open.key == *key {
                    open.loading_newest = false;
                    open.refresh_newest = false;
                }
            }
        }
        _ => {}
    }
}

/// A network answered its people search (`Change::People` or `Change::Searched`): read again.
pub fn on_people_changed(app: &mut App) -> bool {
    if !app.search.open || app.search.mode != Mode::All {
        return false;
    }
    let query = app.search.query.trim().to_owned();
    if query.chars().count() < SEARCH_MIN_CHARS {
        return false;
    }
    app.search.people_seq = app.search.people_seq.wrapping_add(1);
    let seq = app.search.people_seq;
    app.search.people_loading = true;
    app.ask(
        Tag::People { seq },
        Request::People {
            network: None,
            relation: None,
            query: Some(query),
            offset: 0,
            limit: PEOPLE_LIMIT,
        },
    );
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DisplayRow {
    Header(&'static str),
    Entry(usize),
}

fn display_rows(entries: &[Entry], mode: Mode) -> Vec<DisplayRow> {
    let mut out = Vec::new();
    let mut last: Option<&'static str> = None;
    for (index, entry) in entries.iter().enumerate() {
        let section = entry.section(mode);
        if last != Some(section) {
            out.push(DisplayRow::Header(section));
            last = Some(section);
        }
        out.push(DisplayRow::Entry(index));
    }
    out
}

fn palette_rect(app: &App) -> Rect {
    let area = Rect::new(0, 0, app.width, app.height);
    if area.width < 10 || area.height < 5 {
        return area;
    }
    let width = area.width.saturating_sub(4).min(76);
    let height = area.height.saturating_sub(4).min(20);
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 3;
    Rect::new(x, y, width, height)
}

fn list_height(app: &App) -> usize {
    let rect = palette_rect(app);
    let inner = ui::inner(rect);
    usize::from(inner.height).saturating_sub(3)
}

fn kind_word(conversation: &Conversation) -> &'static str {
    match conversation.kind {
        ConversationKind::Direct => "Direct",
        ConversationKind::Group if conversation.meeting => "Meeting",
        ConversationKind::Group => "Group",
        ConversationKind::Channel | ConversationKind::Announcement => "Channel",
        ConversationKind::Voice => "Voice",
        ConversationKind::Forum => "Forum",
        ConversationKind::Thread => "Thread",
    }
}

fn entry_text(app: &App, entry: &Entry) -> (String, String) {
    match entry {
        Entry::Command(command) => (command.label.clone(), command.context.clone()),
        Entry::Conversation(row) => {
            let title = if row.title.is_empty() {
                "(untitled)".to_owned()
            } else {
                row.title.clone()
            };
            let place = if !row.space_title.is_empty() {
                if row.group_title.is_empty() {
                    row.space_title.clone()
                } else {
                    format!("{} › {}", row.space_title, row.group_title)
                }
            } else {
                kind_word(row).to_owned()
            };
            let mark = crate::icons::mark(row.key.network, app.nerd_icons);
            (
                title,
                format!("{mark} {} · {place}", row.key.network.label()),
            )
        }
        Entry::Person { person, existing } => {
            let handle = if person.handle.is_empty() {
                String::new()
            } else {
                format!(" @{}", person.handle.trim_start_matches('@'))
            };
            if existing.is_some() {
                (
                    person.name.clone(),
                    format!("Open direct · {}{handle}", person.key.network.label()),
                )
            } else {
                (
                    format!("New direct with {}", person.name),
                    format!(
                        "Start a new {} chat{handle} (asks first)",
                        person.key.network.label()
                    ),
                )
            }
        }
        Entry::Hit { hit, remote } => {
            let sender = if hit.outgoing {
                "You"
            } else {
                hit.sender.as_str()
            };
            let title = if hit.title.is_empty() {
                hit.conversation.id.clone()
            } else {
                hit.title.clone()
            };
            let snippet = if hit.snippet.is_empty() {
                "(message)".to_owned()
            } else {
                hit.snippet.clone()
            };
            let suffix = if *remote { " · network" } else { "" };
            (
                snippet,
                format!(
                    "{sender} · {title} · {}{suffix}",
                    hit.conversation.network.label()
                ),
            )
        }
    }
}

fn entry_line(app: &App, entry: &Entry, width: usize, selected: bool) -> Line<'static> {
    let (title, context) = entry_text(app, entry);
    let title = text::truncate(&title, width);
    let used = text::display_width(&title);
    let context = if width > used + 2 {
        text::truncate(&context, width - used - 2)
    } else {
        String::new()
    };
    let title_style = if selected {
        Style::default()
            .fg(Color::Black)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::White)
    };
    let context_style = if selected {
        Style::default().fg(Color::Black)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let mut spans = vec![Span::styled(title, title_style)];
    if !context.is_empty() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(context, context_style));
    }
    Line::from(spans)
}

struct PaletteLayout {
    rect: Rect,
    inner: Rect,
    entries: Vec<Entry>,
    display: Vec<DisplayRow>,
    top: usize,
    list_h: usize,
}

fn rect_has(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x + rect.width
        && row >= rect.y
        && row < rect.y + rect.height
}

/// The overlay rectangle, its inside, visible rows and scroll top, shared by drawing,
/// hit-testing and wheel scrolling so they cannot drift.
fn palette_layout(app: &App) -> Option<PaletteLayout> {
    if !app.search.open {
        return None;
    }
    let area = Rect::new(0, 0, app.width, app.height);
    if area.width < 10 || area.height < 5 {
        return None;
    }
    let rect = palette_rect(app);
    if rect.width == 0 || rect.height == 0 {
        return None;
    }
    let inner = ui::inner(rect);
    if inner.width == 0 || inner.height == 0 {
        return None;
    }
    let entries = app.search.entries(app);
    let display = display_rows(&entries, app.search.mode);
    let list_h = usize::from(inner.height).saturating_sub(3);
    let mut top = app.search.scroll.min(display.len().saturating_sub(list_h));
    let selected_index = if entries.is_empty() {
        0
    } else {
        app.search.selected.min(entries.len() - 1)
    };
    if let Some(row) = display
        .iter()
        .position(|row| matches!(row, DisplayRow::Entry(index) if *index == selected_index))
    {
        if row < top {
            top = row;
        } else if list_h > 0 && row >= top + list_h {
            top = row + 1 - list_h;
        }
    }
    Some(PaletteLayout {
        rect,
        inner,
        entries,
        display,
        top,
        list_h,
    })
}

/// Clicks one visible palette entry, with the same confirmation rules as Enter.
pub fn mouse_click(app: &mut App, col: u16, row: u16, now: Instant) -> bool {
    let Some(layout) = palette_layout(app) else {
        return false;
    };
    if !rect_has(layout.inner, col, row) {
        return false;
    }
    let list_y = layout.inner.y + 2;
    if row < list_y {
        return false;
    }
    let offset = usize::from(row - list_y);
    if offset >= layout.list_h {
        return false;
    }
    let row_index = layout.top + offset;
    let Some(DisplayRow::Entry(index)) = layout.display.get(row_index) else {
        return false;
    };
    let index = *index;
    if let Some(confirming) = app.search.confirm.clone() {
        let same = matches!(
            layout.entries.get(index),
            Some(Entry::Person { person, .. }) if person.key == confirming.key
        );
        if same {
            app.search.confirm = None;
            close(app);
            app.ask(
                Tag::StartDirect {
                    person: confirming.key.clone(),
                },
                Request::StartDirect {
                    person: confirming.key,
                },
            );
            return true;
        }
        app.search.confirm = None;
    }
    app.search.selected = index;
    pick(app, now)
}

/// Scrolls the palette selection under the pointer; focus and any draft are untouched.
pub fn mouse_wheel(app: &mut App, col: u16, row: u16, delta: isize) -> bool {
    let Some(layout) = palette_layout(app) else {
        return false;
    };
    if !rect_has(layout.rect, col, row) {
        return false;
    }
    move_selection(app, delta);
    true
}

/// Draws the palette over the whole frame when it is open.
pub fn draw(frame: &mut Frame, app: &App) {
    let Some(layout) = palette_layout(app) else {
        return;
    };
    let rect = layout.rect;
    let inner = layout.inner;
    frame.render_widget(Clear, rect);
    let title = match app.search.mode {
        Mode::All => " Command palette ",
        Mode::Messages => " Search messages ",
    };
    let block = Block::bordered()
        .title(title)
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
        Span::raw(app.search.query.clone()),
        Span::styled("▌", Style::default().fg(Color::Cyan)),
    ]);
    frame.render_widget(
        Paragraph::new(input),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let entries = &layout.entries;
    let display = &layout.display;
    let list_h = layout.list_h;
    let top = layout.top;
    let selected_index = if entries.is_empty() {
        0
    } else {
        app.search.selected.min(entries.len() - 1)
    };
    if inner.height >= 3 {
        let (status, status_style) = if let Some(person) = &app.search.confirm {
            (
                format!(
                    "Start a new direct chat with {} on {}? Enter confirms · Esc cancels",
                    person.name,
                    person.key.network.label()
                ),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            )
        } else if let Some(notice) = &app.notice {
            (notice.clone(), Style::default().fg(Color::LightRed))
        } else if app.search.loading_any() || app.search.due.is_some() {
            (
                "Searching…".to_owned(),
                Style::default().fg(Color::DarkGray),
            )
        } else if entries.is_empty() {
            let words = match app.search.mode {
                Mode::All => {
                    if app.search.query.trim().is_empty() {
                        "Type to find a conversation, person or command."
                    } else {
                        "No matches."
                    }
                }
                Mode::Messages => {
                    if app.search.query.trim().is_empty() {
                        "Type to search messages; Enter searches networks."
                    } else {
                        "No messages found."
                    }
                }
            };
            (words.to_owned(), Style::default().fg(Color::DarkGray))
        } else if let Some(note) = &app.search.remote_note {
            (note.clone(), Style::default().fg(Color::DarkGray))
        } else {
            (String::new(), Style::default())
        };
        frame.render_widget(
            Paragraph::new(text::truncate(&status, width)).style(status_style),
            Rect::new(inner.x, inner.y + 1, inner.width, 1),
        );
    }
    let footer = if app.search.confirm.is_some() {
        "Enter confirm  Esc cancel".to_owned()
    } else {
        match app.search.mode {
            Mode::All => "↑↓ move  Enter run  Ctrl+K/Esc close".to_owned(),
            Mode::Messages => {
                "↑↓ move  Enter search networks  Ctrl+K/Esc close".to_owned()
            }
        }
    };
    frame.render_widget(
        Paragraph::new(text::truncate(&footer, width)).style(Style::default().fg(Color::DarkGray)),
        Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1),
    );
    let list_y = inner.y + 2;
    for (row, item) in display.iter().skip(top).take(list_h).enumerate() {
        let y = list_y + row as u16;
        match item {
            DisplayRow::Header(label) => {
                let words = format!("── {label} ──");
                frame.render_widget(
                    Paragraph::new(text::truncate(&words, width)).style(
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Rect::new(inner.x, y, inner.width, 1),
                );
            }
            DisplayRow::Entry(index) => {
                let selected = *index == selected_index;
                let line = entry_line(app, &entries[*index], width, selected);
                let style = if selected {
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::White)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                frame.render_widget(
                    Paragraph::new(line).style(style),
                    Rect::new(inner.x, y, inner.width, 1),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Msg;
    use protocol::{
        AccountKey, AccountStatus, ConversationKind, ErrorCode, InboxCounts, Link, Response,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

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
            can: Default::default(),
            send_as: Vec::new(),
        }
    }

    fn conversation_on(network: Network, id: &str, title: &str) -> Conversation {
        let account = AccountKey {
            network,
            account: "1".into(),
        };
        Conversation::new(Key::new(&account, id), ConversationKind::Direct, title)
    }

    fn hit(conversation: &Conversation, id: &str, snippet: &str) -> MessageHit {
        MessageHit {
            conversation: conversation.key.clone(),
            message_id: id.into(),
            sent: 1_700_000_000,
            sender: "Ada".into(),
            snippet: snippet.into(),
            title: conversation.title.clone(),
            space_title: conversation.space_title.clone(),
            outgoing: false,
            age_restricted: false,
        }
    }

    fn answer(app: &mut App, tag: Tag, response: Response, now: Instant) {
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(response)),
            },
            now,
        );
    }

    fn type_text(app: &mut App, text: &str, now: Instant) {
        for c in text.chars() {
            app.update(Msg::Key(key(KeyCode::Char(c), KeyModifiers::NONE)), now);
        }
    }

    fn open_palette(app: &mut App, now: Instant) {
        app.update(
            Msg::Key(key(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(app.search.open);
    }

    fn select_label(app: &mut App, label: &str) {
        let entries = app.search.entries(app);
        let index = entries
            .iter()
            .position(|entry| match entry {
                Entry::Command(command) => command.label == label,
                Entry::Conversation(row) => row.title == label,
                Entry::Person { person, .. } => {
                    person.name == label || format!("New direct with {}", person.name) == label
                }
                Entry::Hit { hit, .. } => hit.snippet == label,
            })
            .unwrap_or_else(|| panic!("no entry {label:?} in {entries:?}"));
        app.search.selected = index;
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

    fn draw_text(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(app.width, app.height)).unwrap();
        terminal.draw(|frame| ui::draw(frame, app)).unwrap();
        buffer_text(&terminal)
    }

    #[test]
    fn ctrl_k_opens_from_both_panes_and_escape_and_ctrl_k_close() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        open_palette(&mut app, now);
        let requests = app.drain_requests();
        assert!(requests.iter().any(|ask| matches!(
            &ask.request,
            Request::Find { network: None, query, .. } if query.is_empty()
        )));
        app.update(Msg::Key(key(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(!app.search.open);

        let row = conversation_on(Network::Discord, "c1", "Ada");
        app.open_conversation(row, now);
        let _ = app.drain_requests();
        open_palette(&mut app, now);
        assert!(app.search.open);
        app.update(
            Msg::Key(key(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(!app.search.open);

        // Ctrl+C still quits even while the palette owns the keys.
        open_palette(&mut app, now);
        app.update(
            Msg::Key(key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(app.quit);
    }

    #[test]
    fn commands_are_one_list_and_typing_filters_them() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord), account(Network::Slack)];
        let labels: Vec<String> = commands(&app)
            .into_iter()
            .map(|entry| entry.label)
            .collect();
        assert_eq!(
            labels,
            vec![
                "Show all networks",
                "Show Discord (1)",
                "Show Slack (2)",
                "Browse Home",
                "Browse Folders",
                "Browse Spaces",
                "Browse Threads",
                "Browse channels",
                "Toggle Unread filter",
                "Jump to next unread",
                "Search messages",
                "Quit",
            ]
        );
        assert_eq!(labels.len(), COMMANDS.len() + 2);

        open_palette(&mut app, now);
        type_text(&mut app, "quit", now);
        let entries = app.search.entries(&app);
        assert!(matches!(
            &entries[0],
            Entry::Command(command) if command.command == Command::Quit
        ));
        // The dynamic message-search entry stays last, after matching commands.
        assert!(matches!(
            entries.last(),
            Some(Entry::Command(command)) if command.command == Command::SearchMessages
        ));
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(app.quit);
        assert!(!app.search.open);

        // A query that matches no command still offers the one message-search entry.
        let mut app = App::new(80, 24);
        open_palette(&mut app, now);
        type_text(&mut app, "budget", now);
        let entries = app.search.entries(&app);
        assert_eq!(entries.len(), 1);
        assert!(matches!(
            &entries[0],
            Entry::Command(command)
                if command.command == Command::SearchMessages
                    && command.label == "Search messages for “budget”"
        ));
    }

    #[test]
    fn palette_view_filter_and_channel_commands_are_wired() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = crate::app::Connection::Live { started: 1 };
        let mut slack = account(Network::Slack);
        slack.can.browse_channels = true;
        app.accounts = vec![slack];
        let _ = app.drain_requests();

        open_palette(&mut app, now);
        let _ = app.drain_requests();
        select_label(&mut app, "Browse Spaces");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(matches!(
            app.nav.view,
            crate::ui::sidebar::View::Spaces { network: Network::Slack, .. }
        ));
        assert!(app
            .drain_requests()
            .iter()
            .any(|ask| matches!(ask.request, Request::Spaces { network: Some(Network::Slack) })));

        open_palette(&mut app, now);
        let _ = app.drain_requests();
        select_label(&mut app, "Browse Home");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(matches!(
            app.nav.view,
            crate::ui::sidebar::View::Home { network: Network::Slack, .. }
        ));

        open_palette(&mut app, now);
        let _ = app.drain_requests();
        select_label(&mut app, "Browse Folders");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(matches!(
            app.nav.view,
            crate::ui::sidebar::View::Folders { network: Network::Slack }
        ));

        // Toggle Unread and Browse channels from a Space tree.
        open_palette(&mut app, now);
        let _ = app.drain_requests();
        select_label(&mut app, "Toggle Unread filter");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.inbox.filter, protocol::InboxFilter::Unread);

        let space = Key::new(&app.accounts[0].key, "s1");
        app.nav.view = crate::ui::sidebar::View::Tree {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        open_palette(&mut app, now);
        let _ = app.drain_requests();
        select_label(&mut app, "Browse channels");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(app.browse.open);
        assert!(app.drain_requests().iter().any(|ask| matches!(
            &ask.request,
            Request::BrowseChannels { space: s, .. } if *s == space
        )));
    }

    #[test]
    fn network_commands_reuse_the_inbox_network_filter() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = crate::app::Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Discord), account(Network::Slack)];
        app.inbox.rows = vec![
            conversation_on(Network::Discord, "d1", "General"),
            conversation_on(Network::Slack, "s1", "Random"),
        ];
        app.inbox.loaded = true;
        app.inbox.total = 2;

        open_palette(&mut app, now);
        let _ = app.drain_requests();
        app.search.query = "slack".into();
        edit_query(&mut app, now);
        let entries = app.search.entries(&app);
        let slack = entries
            .iter()
            .position(|entry| matches!(
                entry,
                Entry::Command(command) if command.command == Command::ShowNetwork(Some(Network::Slack))
            ))
            .expect("show slack command");
        app.search.selected = slack;
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.inbox.network, Some(Network::Slack));
        assert!(!app.search.open);
        let requests = app.drain_requests();
        assert!(requests.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox {
                network: Some(Network::Slack),
                offset: 0,
                ..
            }
        )));

        // The same command palette entry clears the filter again.
        open_palette(&mut app, now);
        let entries = app.search.entries(&app);
        assert!(matches!(
            &entries[0],
            Entry::Command(command) if command.command == Command::ShowNetwork(None)
        ));
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.inbox.network, None);
        let requests = app.drain_requests();
        assert!(requests
            .iter()
            .any(|ask| matches!(ask.request, Request::Inbox { network: None, .. })));

        // Option+number writes the same filter field.
        app.accounts = vec![account(Network::Discord)];
        app.update(Msg::Key(key(KeyCode::Char('1'), KeyModifiers::ALT)), now);
        assert_eq!(app.inbox.network, Some(Network::Discord));
    }

    #[test]
    fn typing_debounces_searches_and_stale_answers_are_ignored() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord)];
        open_palette(&mut app, now);
        let initial = app.drain_requests();
        assert_eq!(initial.len(), 1);
        assert!(matches!(
            initial[0].request,
            Request::Find { network: None, .. }
        ));

        type_text(&mut app, "ma", now);
        assert!(
            app.drain_requests().is_empty(),
            "typing waits for the pause"
        );
        let due = app.next_deadline().expect("debounce deadline");
        assert_eq!(due, now + DEBOUNCE);
        assert!(!app.on_timer(now + DEBOUNCE - Duration::from_millis(1)));
        assert!(app.drain_requests().is_empty());
        assert!(app.on_timer(now + DEBOUNCE));
        let requests = app.drain_requests();
        let find = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::Find { .. }))
            .expect("find request");
        assert!(matches!(
            &find.request,
            Request::Find { network: None, query, .. } if query == "ma"
        ));
        let people = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::People { .. }))
            .expect("people request");
        assert!(matches!(
            &people.request,
            Request::People { network: None, query: Some(q), offset: 0, .. } if q == "ma"
        ));
        let search = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::SearchMessages { .. }))
            .expect("message search request");
        assert!(matches!(
            &search.request,
            Request::SearchMessages { network: None, conversation: None, query, .. } if query == "ma"
        ));
        let old_find = find.tag.clone();
        let old_people = people.tag.clone();
        let old_search = search.tag.clone();

        // A new keystroke replaces the in-flight searches and clears their results.
        type_text(&mut app, "r", now);
        let stale = conversation_on(Network::Discord, "d1", "Mary");
        answer(
            &mut app,
            old_find.clone(),
            Response::Conversations {
                conversations: vec![stale.clone()],
                total: 1,
                counts: InboxCounts::default(),
            },
            now,
        );
        assert!(app.search.conversations.is_empty());
        answer(
            &mut app,
            old_people.clone(),
            Response::People {
                people: vec![Person::new(stale.key.clone(), "Mary")],
                total: 1,
                settled: Vec::new(),
            },
            now,
        );
        assert!(app.search.people.is_empty());
        answer(
            &mut app,
            old_search.clone(),
            Response::MessageHits {
                hits: vec![hit(&stale, "m1", "old")],
                cursor: None,
                not_searched: Vec::new(),
                total: None,
            },
            now,
        );
        assert!(app.search.local_hits.is_empty());

        assert!(app.on_timer(now + DEBOUNCE));
        let fresh = app.drain_requests();
        let find = fresh
            .iter()
            .find(|ask| matches!(ask.request, Request::Find { .. }))
            .unwrap();
        let people = fresh
            .iter()
            .find(|ask| matches!(ask.request, Request::People { .. }))
            .unwrap();
        let search = fresh
            .iter()
            .find(|ask| matches!(ask.request, Request::SearchMessages { .. }))
            .unwrap();
        assert_ne!(find.tag, old_find);
        let row = conversation_on(Network::Discord, "d1", "Mary");
        answer(
            &mut app,
            find.tag.clone(),
            Response::Conversations {
                conversations: vec![row.clone()],
                total: 1,
                counts: InboxCounts::default(),
            },
            now,
        );
        answer(
            &mut app,
            people.tag.clone(),
            Response::People {
                people: vec![Person::new(row.key.clone(), "Mary")],
                total: 1,
                settled: Vec::new(),
            },
            now,
        );
        answer(
            &mut app,
            search.tag.clone(),
            Response::MessageHits {
                hits: vec![hit(&row, "m1", "mar greeting")],
                cursor: None,
                not_searched: Vec::new(),
                total: None,
            },
            now,
        );
        let entries = app.search.entries(&app);
        let sections: Vec<&str> = entries
            .iter()
            .map(|entry| entry.section(app.search.mode))
            .collect();
        assert!(sections.contains(&"Conversations"));
        assert!(sections.contains(&"People"));
        assert!(sections.contains(&"Messages"));
    }

    #[test]
    fn conversation_result_opens_existing_conversation_and_closes_palette() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord), account(Network::Slack)];
        open_palette(&mut app, now);
        let _ = app.drain_requests();
        type_text(&mut app, "general", now);
        app.on_timer(now + DEBOUNCE);
        let requests = app.drain_requests();
        let find = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::Find { .. }))
            .unwrap();
        let general = conversation_on(Network::Discord, "d1", "General");
        let random = conversation_on(Network::Slack, "s1", "Random");
        answer(
            &mut app,
            find.tag.clone(),
            Response::Conversations {
                conversations: vec![general.clone(), random],
                total: 2,
                counts: InboxCounts::default(),
            },
            now,
        );
        select_label(&mut app, "General");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(!app.search.open);
        assert_eq!(
            app.open.as_ref().map(|open| open.key.clone()),
            Some(general.key.clone())
        );
        let requests = app.drain_requests();
        assert!(requests.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: Page::Newest, .. } if *conversation == general.key
        )));
    }

    #[test]
    fn people_open_an_existing_direct_or_ask_before_start_direct() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord)];
        let ada = Person::new(
            Key {
                network: Network::Discord,
                account: "1".into(),
                id: "ada".into(),
            },
            "Ada Lovelace",
        );
        let mut ada_row = conversation_on(Network::Discord, "dm-ada", "Ada Lovelace");
        ada_row.peer = Some("ada".into());
        app.inbox.rows = vec![ada_row.clone()];
        app.inbox.loaded = true;

        open_palette(&mut app, now);
        let _ = app.drain_requests();
        type_text(&mut app, "ada", now);
        app.on_timer(now + DEBOUNCE);
        let requests = app.drain_requests();
        let find = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::Find { .. }))
            .unwrap()
            .tag
            .clone();
        let people = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::People { .. }))
            .unwrap()
            .tag
            .clone();
        answer(
            &mut app,
            find,
            Response::Conversations {
                conversations: vec![ada_row.clone()],
                total: 1,
                counts: InboxCounts::default(),
            },
            now,
        );
        answer(
            &mut app,
            people,
            Response::People {
                people: vec![ada.clone()],
                total: 1,
                settled: Vec::new(),
            },
            now,
        );
        select_label(&mut app, "Ada Lovelace");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(!app.search.open);
        assert_eq!(
            app.open.as_ref().map(|open| open.key.clone()),
            Some(ada_row.key.clone())
        );
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::StartDirect { .. })));

        // A person without a direct asks first, in clearly labelled words, and sends nothing
        // until a second Enter.
        let bea = Person::new(
            Key {
                network: Network::Discord,
                account: "1".into(),
                id: "bea".into(),
            },
            "Bea",
        );
        let _ = app.drain_requests();
        open_palette(&mut app, now);
        let _ = app.drain_requests();
        type_text(&mut app, "bea", now);
        app.on_timer(now + DEBOUNCE);
        let requests = app.drain_requests();
        let people = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::People { .. }))
            .unwrap()
            .tag
            .clone();
        answer(
            &mut app,
            people,
            Response::People {
                people: vec![bea.clone()],
                total: 1,
                settled: Vec::new(),
            },
            now,
        );
        let entries = app.search.entries(&app);
        assert!(entries.iter().any(|entry| matches!(
            entry,
            Entry::Person { person, existing: None } if person.name == "Bea"
        )));
        select_label(&mut app, "New direct with Bea");
        let screen = draw_text(&app);
        assert!(screen.contains("New direct with Bea"), "{screen}");
        assert!(screen.contains("asks first"), "{screen}");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(app.search.open);
        assert!(app.search.confirm.is_some());
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::StartDirect { .. })));
        let screen = draw_text(&app);
        assert!(
            screen.contains("Start a new direct chat with Bea on Discord?"),
            "{screen}"
        );
        assert!(screen.contains("Enter confirms"), "{screen}");

        // Esc cancels the confirmation without closing the palette.
        app.update(Msg::Key(key(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(app.search.open);
        assert!(app.search.confirm.is_none());

        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(app.search.confirm.is_some());
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(!app.search.open);
        let requests = app.drain_requests();
        let started = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::StartDirect { .. }))
            .expect("explicit StartDirect request");
        assert!(matches!(
            &started.request,
            Request::StartDirect { person } if *person == bea.key
        ));
        let started = started.tag.clone();
        assert!(matches!(&started, Tag::StartDirect { person } if *person == bea.key));
        let new_row = conversation_on(Network::Discord, "dm-bea", "Bea");
        answer(
            &mut app,
            started,
            Response::Conversation {
                conversation: new_row.clone(),
            },
            now,
        );
        assert!(!app.search.open);
        assert_eq!(
            app.open.as_ref().map(|open| open.key.clone()),
            Some(new_row.key.clone())
        );
    }

    #[test]
    fn message_search_mode_debounces_local_and_network_and_jumps_to_the_hit() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Slack)];
        let general = conversation_on(Network::Slack, "s1", "General");
        open_palette(&mut app, now);
        let _ = app.drain_requests();
        type_text(&mut app, "search", now);
        let entries = app.search.entries(&app);
        assert!(matches!(
            &entries[0],
            Entry::Command(command) if command.command == Command::SearchMessages
        ));
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.search.mode, Mode::Messages);
        assert!(app.search.open);
        let _ = app.drain_requests();

        // Replace the query with the message text.
        app.update(
            Msg::Key(key(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            now,
        );
        type_text(&mut app, "budget", now);
        assert!(
            app.drain_requests().is_empty(),
            "network search is debounced too"
        );
        assert!(app.on_timer(now + DEBOUNCE));
        let requests = app.drain_requests();
        let local = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::SearchMessages { .. }))
            .expect("local SearchMessages");
        assert!(matches!(
            &local.request,
            Request::SearchMessages { network: None, conversation: None, query, .. } if query == "budget"
        ));
        assert!(matches!(local.tag, Tag::Search { network: false, .. }));
        let remote = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::SearchNetwork { .. }))
            .expect("network SearchNetwork");
        assert!(matches!(
            &remote.request,
            Request::SearchNetwork { network: None, conversation: None, space: None, account: None, query, .. } if query == "budget"
        ));
        assert!(matches!(remote.tag, Tag::Search { network: true, .. }));
        let local_tag = local.tag.clone();
        let remote_tag = remote.tag.clone();

        let local_hit = hit(&general, "m5", "the budget line");
        let remote_conversation = conversation_on(Network::Slack, "s2", "Finance");
        let remote_hit = hit(&remote_conversation, "m9", "budget approved");
        answer(
            &mut app,
            local_tag,
            Response::MessageHits {
                hits: vec![local_hit.clone()],
                cursor: None,
                not_searched: Vec::new(),
                total: None,
            },
            now,
        );
        answer(
            &mut app,
            remote_tag,
            Response::MessageHits {
                hits: vec![remote_hit.clone()],
                cursor: None,
                not_searched: vec![Network::Telegram],
                total: Some(1),
            },
            now,
        );
        assert_eq!(app.search.local_hits.len(), 1);
        assert_eq!(app.search.remote_hits.len(), 1);
        let screen = draw_text(&app);
        assert!(screen.contains("Search messages"), "{screen}");
        assert!(screen.contains("the budget line"), "{screen}");
        assert!(screen.contains("budget approved"), "{screen}");
        assert!(screen.contains("Cached messages"), "{screen}");
        assert!(screen.contains("Network results"), "{screen}");

        select_label(&mut app, "the budget line");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(!app.search.open);
        assert_eq!(
            app.open.as_ref().map(|open| open.key.clone()),
            Some(general.key.clone())
        );
        let requests = app.drain_requests();
        assert!(requests.iter().any(|ask| matches!(
            &ask.tag,
            Tag::MessagesAround { key, message_id } if *key == general.key && message_id == "m5"
        )));
        assert!(requests.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: Page::Around { id }, .. }
                if *conversation == general.key && id == "m5"
        )));
        let around = requests
            .iter()
            .find(|ask| matches!(ask.tag, Tag::MessagesAround { .. }))
            .unwrap()
            .tag
            .clone();
        let messages: Vec<Message> = (0..30)
            .map(|n| {
                let id = format!("m{n}");
                let text = if n == 5 { "the budget line" } else { "filler" };
                Message::plain(&id, "Ada", text, 1_700_000_000 + n as i64, false)
            })
            .collect();
        answer(
            &mut app,
            around,
            Response::Messages {
                conversation: general.key.clone(),
                messages,
                last_read: None,
                older: true,
                newer: true,
            },
            now,
        );
        let open = app.open.as_ref().expect("open conversation");
        assert!(open.loaded);
        assert_eq!(open.messages.len(), 30);
        let (width, height) = pane_dims(&app);
        let laid = messages::layout(&open.messages, width, unix_now());
        let total = laid.lines.len();
        let offset = open.offset_from_bottom.min(total.saturating_sub(height));
        let end = total.saturating_sub(offset);
        let start = end.saturating_sub(height);
        let lines = &laid.line_messages[start..end];
        assert!(
            lines
                .iter()
                .any(|index| index.is_some_and(|index| open.messages[index].id == "m5")),
            "the jumped-to message is on screen"
        );
    }

    #[test]
    fn jump_to_next_unread_moves_to_and_opens_the_next_unread_row() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord)];
        let mut rows = Vec::new();
        for (id, title, unread) in [
            ("a", "A", 0u32),
            ("b", "B", 2),
            ("c", "C", 0),
            ("d", "D", 1),
        ] {
            let mut row = conversation_on(Network::Discord, id, title);
            row.unread = unread;
            rows.push(row);
        }
        app.inbox.rows = rows.clone();
        app.inbox.loaded = true;
        app.inbox.selected = 0;

        open_palette(&mut app, now);
        let _ = app.drain_requests();
        type_text(&mut app, "unread", now);
        let entries = app.search.entries(&app);
        let index = entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    Entry::Command(command) if command.command == Command::NextUnread
                )
            })
            .expect("jump to next unread command");
        app.search.selected = index;
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(!app.search.open);
        assert_eq!(app.inbox.selected, 1);
        assert_eq!(
            app.open.as_ref().map(|open| open.key.clone()),
            Some(rows[1].key.clone())
        );

        open_palette(&mut app, now);
        let _ = app.drain_requests();
        type_text(&mut app, "unread", now);
        let entries = app.search.entries(&app);
        let index = entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    Entry::Command(command) if command.command == Command::NextUnread
                )
            })
            .unwrap();
        app.search.selected = index;
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.inbox.selected, 3);
        assert_eq!(
            app.open.as_ref().map(|open| open.key.clone()),
            Some(rows[3].key.clone())
        );

        // Nothing unread says so.
        for row in &mut app.inbox.rows {
            row.unread = 0;
        }
        open_palette(&mut app, now);
        type_text(&mut app, "unread", now);
        let entries = app.search.entries(&app);
        let index = entries
            .iter()
            .position(|entry| {
                matches!(
                    entry,
                    Entry::Command(command) if command.command == Command::NextUnread
                )
            })
            .unwrap();
        app.search.selected = index;
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.notice.as_deref(), Some("No unread conversations."));
    }

    #[test]
    fn palette_draw_shows_commands_and_sections() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord)];
        open_palette(&mut app, now);
        let screen = draw_text(&app);
        assert!(screen.contains("Command palette"), "{screen}");
        assert!(screen.contains("Show all networks"), "{screen}");
        assert!(screen.contains("Show Discord (1)"), "{screen}");
        assert!(screen.contains("Jump to next unread"), "{screen}");
        assert!(screen.contains("Search messages"), "{screen}");
        assert!(screen.contains("Quit"), "{screen}");
        assert!(screen.contains("Esc close"), "{screen}");
    }

    #[test]
    fn people_changes_refresh_an_open_people_search() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord)];
        open_palette(&mut app, now);
        let _ = app.drain_requests();
        type_text(&mut app, "ma", now);
        app.on_timer(now + DEBOUNCE);
        let requests = app.drain_requests();
        let people = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::People { .. }))
            .unwrap()
            .tag
            .clone();
        let account_key = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![protocol::Change::People {
                    account: account_key,
                    person: None,
                }],
            },
            now,
        );
        let refreshed = app.drain_requests();
        let new_people = refreshed
            .iter()
            .find(|ask| matches!(ask.request, Request::People { .. }))
            .expect("people read again");
        assert_ne!(new_people.tag, people);
        // The old answer is stale now.
        let row = conversation_on(Network::Discord, "d1", "Mary");
        answer(
            &mut app,
            people,
            Response::People {
                people: vec![Person::new(row.key.clone(), "Old Mary")],
                total: 1,
                settled: Vec::new(),
            },
            now,
        );
        assert!(app.search.people.is_empty());
    }

    #[test]
    fn start_direct_error_shows_chatds_words_and_clears_confirmation() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let person = Person::new(
            Key {
                network: Network::Discord,
                account: "1".into(),
                id: "bea".into(),
            },
            "Bea",
        );
        open_palette(&mut app, now);
        let _ = app.drain_requests();
        app.search.confirm = Some(person.clone());
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        let requests = app.drain_requests();
        let tag = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::StartDirect { .. }))
            .unwrap()
            .tag
            .clone();
        answer(
            &mut app,
            tag,
            Response::Error {
                code: ErrorCode::Refused,
                detail: "You cannot message this person.".into(),
            },
            now,
        );
        assert_eq!(
            app.notice.as_deref(),
            Some("You cannot message this person.")
        );
        assert!(app.search.confirm.is_none());
    }

    #[test]
    fn palette_typing_types_option_digits_composed_chars_and_command_keys_as_text() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.accounts = vec![account(Network::Discord)];
        app.inbox.rows = vec![conversation_on(Network::Discord, "c1", "Ada")];
        app.inbox.loaded = true;
        let _ = app.drain_requests();
        open_palette(&mut app, now);
        let _ = app.drain_requests();
        app.update(
            Msg::Key(key(KeyCode::Char('1'), KeyModifiers::ALT)),
            now,
        );
        type_text(&mut app, "¡qjkxtsinfr ", now);
        assert_eq!(app.search.query, "1¡qjkxtsinfr ");
        assert!(!app.quit);
        assert_eq!(app.inbox.network, None);
        assert!(app.search.open);
        let asks = app.drain_requests();
        assert!(asks.iter().all(|ask| !matches!(
            ask.request,
            Request::Inbox { .. } | Request::MarkRead { .. } | Request::Send { .. }
        )));
    }

    #[test]
    fn palette_opens_a_space_or_thread_conversation_through_open_key() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.accounts = vec![account(Network::Discord)];
        let space = conversation_on(Network::Discord, "t99", "Thread in Driftwood");
        assert!(space.key.id == "t99");
        let _ = app.drain_requests();
        open_palette(&mut app, now);
        let asks = app.drain_requests();
        let find_tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::Find { .. }))
            .map(|ask| ask.tag.clone())
            .unwrap();
        answer(
            &mut app,
            find_tag,
            Response::Conversations {
                conversations: vec![space.clone()],
                total: 1,
                counts: InboxCounts::default(),
            },
            now,
        );
        select_label(&mut app, "Thread in Driftwood");
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.open.as_ref().map(|open| open.key.clone()), Some(space.key.clone()));
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: Page::Newest, .. } if *conversation == space.key
        )));
        assert!(
            asks.iter().any(|ask| matches!(
                &ask.request,
                Request::Conversation { conversation } if *conversation == space.key
            )),
            "an unknown space or thread row is refreshed through the open_key path"
        );
    }


    fn mouse_message(
        kind: crossterm::event::MouseEventKind,
        column: u16,
        row: u16,
    ) -> Msg {
        Msg::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn click_point(app: &App, label: &str) -> (u16, u16) {
        let layout = palette_layout(app).expect("palette layout");
        let index = layout
            .entries
            .iter()
            .position(|entry| match entry {
                Entry::Command(command) => command.label == label,
                Entry::Conversation(row) => row.title == label,
                Entry::Person { person, .. } => {
                    person.name == label || format!("New direct with {}", person.name) == label
                }
                Entry::Hit { hit, .. } => hit.snippet == label,
            })
            .unwrap_or_else(|| panic!("no entry {label:?}"));
        let display_row = layout
            .display
            .iter()
            .position(|row| matches!(row, DisplayRow::Entry(i) if *i == index))
            .expect("entry row");
        assert!(
            display_row >= layout.top && display_row < layout.top + layout.list_h,
            "entry {label:?} is visible"
        );
        (
            layout.inner.x + 2,
            layout.inner.y + 2 + (display_row - layout.top) as u16,
        )
    }

    fn no_send_delete_or_direct(asks: &[crate::app::Ask]) -> bool {
        asks.iter().all(|ask| {
            !matches!(
                ask.request,
                Request::Send { .. }
                    | Request::Delete { .. }
                    | Request::Discard { .. }
                    | Request::StartDirect { .. }
            )
        })
    }

    #[test]
    fn mouse_click_on_a_palette_conversation_opens_it_through_open_key() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.accounts = vec![account(Network::Discord)];
        let space = conversation_on(Network::Discord, "t99", "Thread in Driftwood");
        let _ = app.drain_requests();
        open_palette(&mut app, now);
        let asks = app.drain_requests();
        let find_tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::Find { .. }))
            .map(|ask| ask.tag.clone())
            .unwrap();
        answer(
            &mut app,
            find_tag,
            Response::Conversations {
                conversations: vec![space.clone()],
                total: 1,
                counts: InboxCounts::default(),
            },
            now,
        );
        let (col, row) = click_point(&app, "Thread in Driftwood");
        app.update(
            mouse_message(
                crossterm::event::MouseEventKind::Down(
                    crossterm::event::MouseButton::Left,
                ),
                col,
                row,
            ),
            now,
        );
        assert!(!app.search.open);
        assert_eq!(
            app.open.as_ref().map(|open| open.key.clone()),
            Some(space.key.clone())
        );
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Conversation { conversation } if *conversation == space.key
        )));
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: Page::Newest, .. } if *conversation == space.key
        )));
        assert!(no_send_delete_or_direct(&asks));
    }

    #[test]
    fn mouse_click_on_a_new_person_asks_before_starting_a_direct_chat() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.accounts = vec![account(Network::Discord)];
        let _ = app.drain_requests();
        open_palette(&mut app, now);
        type_text(&mut app, "bea", now);
        app.on_timer(now + DEBOUNCE);
        let asks = app.drain_requests();
        let people = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::People { .. }))
            .expect("people search")
            .tag
            .clone();
        let find = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Find { .. }))
            .expect("find")
            .tag
            .clone();
        answer(
            &mut app,
            find,
            Response::Conversations {
                conversations: Vec::new(),
                total: 0,
                counts: InboxCounts::default(),
            },
            now,
        );
        let bea = Person::new(
            Key {
                network: Network::Discord,
                account: "1".into(),
                id: "bea".into(),
            },
            "Bea",
        );
        answer(
            &mut app,
            people,
            Response::People {
                people: vec![bea.clone()],
                total: 1,
                settled: Vec::new(),
            },
            now,
        );
        let (col, row) = click_point(&app, "New direct with Bea");
        let click = || {
            mouse_message(
                crossterm::event::MouseEventKind::Down(
                    crossterm::event::MouseButton::Left,
                ),
                col,
                row,
            )
        };
        let _ = app.drain_requests();
        // First click only asks; nothing is started.
        app.update(click(), now);
        assert!(app.search.open);
        assert!(app.search.confirm.is_some());
        let asks = app.drain_requests();
        assert!(asks.iter().all(|ask| !matches!(ask.request, Request::StartDirect { .. })));
        // Clicking the same entry again confirms, just like the second Enter.
        app.update(click(), now);
        assert!(!app.search.open);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::StartDirect { person } if person == &bea.key
        )));
        assert!(asks.iter().all(|ask| !matches!(
            ask.request,
            Request::Send { .. } | Request::Delete { .. } | Request::Discard { .. }
        )));
    }

    #[test]
    fn mouse_wheel_in_the_palette_moves_selection_without_touching_query_focus_or_draft() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.accounts = vec![account(Network::Discord)];
        let first = conversation_on(Network::Discord, "c1", "Ada");
        app.inbox.rows = vec![first.clone()];
        app.inbox.loaded = true;
        app.open_conversation(first.clone(), now);
        let conv_key = first.key.clone();
        let _ = app.drain_requests();
        app.update(Msg::Key(key(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Paste("keep me".into()), now);
        assert!(app.composer.is_focused_for(&conv_key));
        let _ = app.drain_requests();
        open_palette(&mut app, now);
        let asks = app.drain_requests();
        let find_tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::Find { .. }))
            .map(|ask| ask.tag.clone())
            .unwrap();
        answer(
            &mut app,
            find_tag,
            Response::Conversations {
                conversations: vec![
                    first.clone(),
                    conversation_on(Network::Discord, "c2", "Grace"),
                ],
                total: 2,
                counts: InboxCounts::default(),
            },
            now,
        );
        let layout = palette_layout(&app).unwrap();
        let before = app.search.selected;
        let col = layout.inner.x + 2;
        let row = layout.inner.y + 3;
        let _ = app.drain_requests();
        let changed = app.update(
            mouse_message(crossterm::event::MouseEventKind::ScrollDown, col, row),
            now,
        );
        assert!(changed);
        assert!(app.search.selected > before);
        assert_eq!(app.search.query, "");
        assert!(app.search.open);
        assert!(app.composer.is_focused_for(&conv_key));
        assert_eq!(app.composer_draft(&conv_key).as_deref(), Some("keep me"));
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));
    }

}
