//! State, the `Msg` enum and update: everything that changes what is on screen.
//!
//! Input, chatd answers and timers all arrive as `Msg` on one channel and go through
//! `App::update`. Panes read `App` and draw; they never call the socket. Requests the app wants
//! to send are collected in an outbox and drained by the event loop, which hands them to
//! `client::request`. Later phases add variants to `Msg`, `Tag` and `KeyAction`, and state here,
//! without changing this flow.

use crate::client::ClientError;
use crate::keys::{self, KeyAction, KeyContext, ScrollStep};
use crate::media::{self, MediaState};
use crate::ui;
use crate::ui::composer::Composer;
use crate::ui::messages;
use crate::ui::search;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use protocol::{
    AccountKey, CatalogKind, Change, Conversation, ErrorCode, InboxCounts, InboxFilter, Key,
    Keychain, Message, Network, NetworkStatus, Page, Request, Response, SendState, Typist,
    Watching, AccountStatus, PAGE_LIMIT,
};
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A change to what is on screen is sent once it has been still this long.
pub const WATCH_QUIET: Duration = Duration::from_millis(200);
/// However long changes keep coming, chatd hears within this.
pub const WATCH_LATEST: Duration = Duration::from_secs(1);
/// After this long without input while focused, `Watching.active` drops to false.
pub const IDLE_AFTER: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusState {
    /// No focus event has arrived. Treated as not focused, and MarkRead is never sent.
    Unknown,
    Focused,
    Unfocused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    KeepsStopping,
    CannotStart,
    OtherVersion,
}

impl Stopped {
    pub fn words(self) -> &'static str {
        match self {
            Stopped::KeepsStopping => {
                "tinyclient's background service stopped several times in a few minutes, so it is not being started again. Press r to try again."
            }
            Stopped::CannotStart => {
                "tinyclient's background service could not be started. Press r to try again."
            }
            Stopped::OtherVersion => {
                "Parts of tinyclient are different versions. Quit and reopen tinyclient."
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connection {
    Starting,
    Live { started: u64 },
    Reconnecting,
    Failed(Stopped),
}

/// The fields of `Response::Status` the client uses. The connection thread sends this when it
/// gets an answer, and `Tag::Status` refreshes it after a `Change::Status`.
#[derive(Debug, Clone)]
pub struct StatusData {
    pub networks: Vec<NetworkStatus>,
    pub accounts: Vec<AccountStatus>,
    pub keychain: Keychain,
    pub started: u64,
}

/// What a request answer belongs to. Later phases add a variant per new request kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tag {
    Status,
    Inbox {
        offset: u32,
        append: bool,
        epoch: u64,
    },
    Row { key: Key },
    MessagesNewest { key: Key },
    MessagesOlder { key: Key, anchor: String },
    Watch { conversation: Option<Key> },
    MarkRead { key: Key, message_id: String },
    NavHome {
        offset: u32,
        append: bool,
        epoch: u64,
    },
    NavFolders { epoch: u64 },
    NavSpaces { epoch: u64 },
    NavTree {
        space: Key,
        offset: u32,
        append: bool,
        epoch: u64,
    },
    NavThreads {
        space: Key,
        offset: u32,
        append: bool,
        epoch: u64,
    },
    NavTopics {
        forum: Key,
        offset: u32,
        append: bool,
        epoch: u64,
    },
    NavCollapse { space: Key, group: String },
    Send { conversation: Key, client_id: String },
    Retry { conversation: Key, client_id: String },
    Discard { conversation: Key, client_id: String },
    Draft { conversation: Key },
    Typing { conversation: Key },
    Edit { conversation: Key, message_id: String },
    Delete { conversation: Key, message_id: String },
    React {
        conversation: Key,
        message_id: String,
        emoji: String,
        on: bool,
        burst: bool,
    },
    Reactions { conversation: Key },
    Catalog {
        kind: CatalogKind,
        token: u64,
        append: bool,
    },
    ComposerEmoji { account: AccountKey },
    Fetch { account: AccountKey, ids: Vec<String> },
    Find { seq: u64 },
    People { seq: u64 },
    Search { seq: u64, network: bool },
    StartDirect { person: Key },
    MessagesAround { key: Key, message_id: String },
}

/// Every kind of input reaches `App::update` as one of these.
#[derive(Debug)]
pub enum Msg {
    Key(KeyEvent),
    Focus(bool),
    Resize(u16, u16),
    Status(StatusData),
    Changes {
        reset: bool,
        changes: Vec<Change>,
    },
    Disconnected,
    Stopped(Stopped),
    Media(media::MediaEvent),
    Answer {
        tag: Tag,
        result: Result<Box<Response>, ClientError>,
    },
    Paste(String),
    Mouse(MouseEvent),
}

/// One request the app wants sent to chatd.
#[derive(Debug)]
pub struct Ask {
    pub tag: Tag,
    pub request: Request,
}

#[derive(Debug, Default)]
pub struct InboxState {
    pub rows: Vec<Conversation>,
    pub total: u32,
    pub counts: InboxCounts,
    pub selected: usize,
    pub scroll: usize,
    pub loaded: bool,
    pub loading: bool,
    pub loading_more: bool,
    /// The network filter sent to chatd, or `None` for all networks.
    pub network: Option<Network>,
    /// Bumped for each first-page request so a late answer from a replaced filter is ignored.
    pub epoch: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActiveTypist {
    pub typist: Typist,
    pub until: Instant,
}

#[derive(Debug)]
pub struct OpenConversation {
    pub key: Key,
    pub row: Conversation,
    pub messages: Vec<Message>,
    pub last_read: Option<String>,
    /// The answer said chatd holds messages older than the oldest one here.
    pub older: bool,
    /// The answer said chatd holds messages newer than the newest one here.
    pub newer: bool,
    pub loaded: bool,
    pub loading_newest: bool,
    pub refresh_newest: bool,
    pub loading_older: bool,
    /// The scroll offset from the bottom, in wrapped lines. 0 follows the newest message.
    pub offset_from_bottom: usize,
    pub typists: Vec<ActiveTypist>,
}

#[derive(Debug, Default)]
struct ReadState {
    /// The newest message id sent as `MarkRead` for each conversation, so the same one is not
    /// sent on every keypress.
    last_sent: HashMap<Key, String>,
    in_flight: Option<(Key, String)>,
}

#[derive(Debug, Default)]
struct WatchState {
    sent: Option<Watching>,
    changed_at: Option<Instant>,
    due: Option<Instant>,
}

impl WatchState {
    fn forget(&mut self) {
        self.sent = None;
        self.changed_at = None;
        self.due = None;
    }
}

/// An in-progress drag of a column divider.
#[derive(Debug, Clone, Copy)]
struct ColumnDrag {
    divider: ui::Divider,
    start_col: u16,
    start_networks: u16,
    start_conversations: u16,
    moved: bool,
}

pub struct App {
    pub connection: Connection,
    pub networks: Vec<NetworkStatus>,
    pub accounts: Vec<AccountStatus>,
    pub keychain: Keychain,
    pub focus: FocusState,
    last_input: Option<Instant>,
    pub width: u16,
    pub height: u16,
    /// Saved column widths; clamped for drawing but never overwritten by shrinking the window.
    pub columns: crate::columns::Columns,
    drag: Option<ColumnDrag>,
    last_border_click: Option<(ui::Divider, Instant)>,
    save_columns: bool,
    pub inbox: InboxState,
    pub nav: crate::ui::sidebar::NavState,
    pub open: Option<OpenConversation>,
    pub composer: Composer,
    pub search: search::Palette,
    /// A one-line message from a refusal or a failed request, cleared on the next keypress.
    pub notice: Option<String>,
    /// Reactions, message selection and the emoji, sticker and GIF picker.
    pub picker: ui::picker::PickerState,
    pub quit: bool,
    pub media: MediaState,
    pub show_spoilers: bool,
    restart_client: bool,
    outbox: Vec<Ask>,
    watch: WatchState,
    read: ReadState,
    started: u64,
}

impl App {
    pub fn new(width: u16, height: u16) -> App {
        App {
            connection: Connection::Starting,
            networks: Vec::new(),
            accounts: Vec::new(),
            keychain: Keychain::default(),
            focus: FocusState::Unknown,
            last_input: None,
            width,
            height,
            columns: crate::columns::Columns::default(),
            drag: None,
            last_border_click: None,
            save_columns: false,
            inbox: InboxState::default(),
            nav: crate::ui::sidebar::NavState::default(),
            open: None,
            composer: Composer::new(),
            search: search::Palette::default(),
            notice: None,
            picker: ui::picker::PickerState::default(),
            quit: false,
            media: MediaState::default(),
            show_spoilers: false,
            restart_client: false,
            outbox: Vec::new(),
            watch: WatchState::default(),
            read: ReadState::default(),
            started: 0,
        }
    }

    /// Builds the app with column widths loaded from the support directory.
    pub fn new_with_columns(width: u16, height: u16, columns: crate::columns::Columns) -> App {
        let mut app = App::new(width, height);
        app.columns = columns;
        app
    }

    /// Hands the current widths to the loop to write off the drawing thread after a drag or reset.
    pub(crate) fn take_save_columns(&mut self) -> Option<crate::columns::Columns> {
        if self.save_columns {
            self.save_columns = false;
            Some(self.columns)
        } else {
            None
        }
    }

    pub fn key_context(&self) -> KeyContext {
        if self.picker.is_open() {
            KeyContext::Picker
        } else if let Some(open) = &self.open {
            if self.composer.is_focused_for(&open.key) {
                KeyContext::Composer
            } else {
                KeyContext::Conversation
            }
        } else {
            KeyContext::Inbox
        }
    }

    pub fn drain_requests(&mut self) -> Vec<Ask> {
        std::mem::take(&mut self.outbox)
    }

    pub(crate) fn queue(&mut self, tag: Tag, request: Request) {
        self.ask(tag, request);
    }

    /// Opens the emoji, sticker and GIF picker for the composer.
    pub fn open_composer_picker(&mut self) -> bool {
        ui::picker::open_for_composer(self)
    }

    /// A pick made in the composer picker: an emoji to insert, or a sticker/GIF to send.
    pub fn take_picker_choice(&mut self) -> Option<ui::picker::Picked> {
        self.picker.take_composer_choice()
    }

    pub fn take_restart_client(&mut self) -> bool {
        std::mem::take(&mut self.restart_client)
    }

    /// Networks shown in the Networks pane, in pane order, numbered from 1.
    pub fn numbered_networks(&self) -> Vec<(Network, usize)> {
        Network::ALL
            .into_iter()
            .filter(|network| {
                self.accounts
                    .iter()
                    .any(|account| account.key.network == *network)
            })
            .enumerate()
            .map(|(index, network)| (network, index + 1))
            .collect()
    }

    pub fn network_number(&self, network: Network) -> Option<usize> {
        self.numbered_networks()
            .into_iter()
            .find_map(|(known, number)| (known == network).then_some(number))
    }

    pub fn network_for_number(&self, number: u8) -> Option<Network> {
        let number = usize::from(number);
        if number == 0 {
            return None;
        }
        self.numbered_networks()
            .into_iter()
            .find_map(|(network, index)| (index == number).then_some(network))
    }

    pub(crate) fn set_inbox_filter(&mut self, network: Option<Network>, now: Instant) -> bool {
        if self.inbox.network == network {
            return false;
        }
        self.inbox.network = network;
        self.inbox.rows.clear();
        self.inbox.total = 0;
        self.inbox.counts = InboxCounts::default();
        self.inbox.selected = 0;
        self.inbox.scroll = 0;
        self.inbox.loaded = false;
        self.inbox.loading = false;
        self.inbox.loading_more = false;
        self.load_inbox_first();
        self.mark_watch_dirty(now);
        true
    }

    pub(crate) fn ask(&mut self, tag: Tag, request: Request) {
        self.outbox.push(Ask { tag, request });
    }

    fn inbox_height(&self) -> usize {
        let panes = ui::panes_for(self);
        if panes.too_small {
            0
        } else {
            usize::from(ui::inner(panes.conversations).height)
        }
    }

    fn message_dims(&self) -> Option<(usize, usize)> {
        let panes = ui::panes_for(self);
        if panes.too_small {
            return None;
        }
        let inner = ui::inner(panes.messages);
        (inner.width > 0 && inner.height > 0)
            .then_some((usize::from(inner.width), usize::from(inner.height)))
    }

    fn is_active(&self, now: Instant) -> bool {
        self.focus == FocusState::Focused
            && self
                .last_input
                .is_some_and(|at| now.saturating_duration_since(at) < IDLE_AFTER)
    }

    fn touch_input(&mut self, now: Instant) {
        if self.focus != FocusState::Focused {
            return;
        }
        let was_active = self.is_active(now);
        self.last_input = Some(now);
        if !was_active {
            self.mark_watch_dirty(now);
        }
    }

    pub(crate) fn mark_watch_dirty(&mut self, now: Instant) {
        let first = *self.watch.changed_at.get_or_insert(now);
        let proposed = (now + WATCH_QUIET).min(first + WATCH_LATEST);
        self.watch.due = Some(self.watch.due.map_or(proposed, |old| old.min(proposed)));
    }

    fn wanted_watching(&self, now: Instant) -> Watching {
        let rows = crate::ui::sidebar::watched_rows(self);
        // Covering the message pane with the palette or picker means the conversation is not
        // readable, the same truth that gates MarkRead.
        let readable = !self.picker.is_open() && !self.search.open;
        let focused = self.focus == FocusState::Focused && readable;
        Watching {
            conversation: self.open.as_ref().map(|pane| pane.key.clone()),
            people: Vec::new(),
            members: None,
            space: crate::ui::sidebar::watched_space(self),
            rows,
            focused,
            active: self.is_active(now) && readable,
        }
    }

    fn send_watch(&mut self, now: Instant) {
        self.watch.due = None;
        self.watch.changed_at = None;
        if !matches!(self.connection, Connection::Live { .. }) {
            return;
        }
        let wanted = self.wanted_watching(now);
        if self.watch.sent.as_ref() == Some(&wanted) {
            return;
        }
        self.watch.sent = Some(wanted.clone());
        let conversation = wanted.conversation.clone();
        self.ask(Tag::Watch { conversation }, Request::Watch(wanted));
    }

    /// The next time the app has something to do (a typing line ending, `active` going idle,
    /// or a debounced `Watch`). `None` means block until a message arrives.
    pub fn next_deadline(&self) -> Option<Instant> {
        let mut deadline: Option<Instant> = None;
        let mut consider = |at: Instant| {
            deadline = Some(deadline.map_or(at, |current| current.min(at)));
        };
        if let Some(open) = &self.open {
            for typist in &open.typists {
                consider(typist.until);
            }
        }
        if self.focus == FocusState::Focused {
            if let Some(at) = self.last_input {
                consider(at + IDLE_AFTER);
            }
        }
        if let Some(due) = self.watch.due {
            consider(due);
        }
        if let Some(at) = self.composer.next_deadline() {
            consider(at);
        }
        if let Some(at) = self.picker.next_deadline() {
            consider(at);
        }
        if let Some(due) = search::next_deadline(self) {
            consider(due);
        }
        deadline
    }

    /// Handles a deadline from `next_deadline`. Returns whether the screen needs a redraw.
    pub fn on_timer(&mut self, now: Instant) -> bool {
        let mut dirty = false;
        if let Some(open) = &mut self.open {
            let before = open.typists.len();
            open.typists.retain(|typist| typist.until > now);
            if open.typists.len() != before {
                dirty = true;
            }
        }
        if self.focus == FocusState::Focused
            && self
                .last_input
                .is_some_and(|at| now.saturating_duration_since(at) >= IDLE_AFTER)
        {
            self.last_input = None;
            self.mark_watch_dirty(now);
        }
        if search::tick(self, now) {
            dirty = true;
        }
        if self.watch.due.is_some_and(|due| due <= now) {
            self.send_watch(now);
        }
        if self
            .composer
            .next_deadline()
            .is_some_and(|due| due <= now)
        {
            self.flush_composer_drafts(now);
        }
        let picker_out = self.picker.on_timer(now);
        for (tag, request) in picker_out.asks {
            self.ask(tag, request);
        }
        if picker_out.dirty {
            dirty = true;
        }
        dirty
    }

    /// Applies one message. Returns whether anything visible may have changed.
    pub fn update(&mut self, msg: Msg, now: Instant) -> bool {
        let covered_before = self.picker.is_open() || self.search.open;
        let dirty = match msg {
            Msg::Key(key) => self.on_key(key, now),
            Msg::Focus(focused) => self.on_focus(focused, now),
            Msg::Resize(width, height) => self.on_resize(width, height, now),
            Msg::Status(data) => self.apply_status_data(data, now),
            Msg::Changes { reset, changes } => self.on_changes(reset, changes, now),
            Msg::Disconnected => {
                self.connection = Connection::Reconnecting;
                self.watch.forget();
                true
            }
            Msg::Stopped(why) => {
                self.connection = Connection::Failed(why);
                self.watch.forget();
                true
            }
            Msg::Paste(text) => self.on_paste(text, now),
            Msg::Mouse(mouse) => self.on_mouse(mouse, now),
            Msg::Media(event) => self.media.on_event(event),
            Msg::Answer { tag, result } => match result {
                Ok(response) => self.on_answer(tag, Ok(*response), now),
                Err(err) => self.on_answer(tag, Err(err), now),
            },
        };
        if covered_before != (self.picker.is_open() || self.search.open)
            && self.open.is_some()
        {
            self.mark_watch_dirty(now);
        }
        self.maybe_mark_read(now);
        if dirty {
            self.sync_media();
        }
        dirty
    }

    fn on_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        let mut dirty = false;
        if key.kind == KeyEventKind::Press {
            if self.notice.take().is_some() {
                dirty = true;
            }
            self.touch_input(now);
            if self.composer.has_confirm() && self.on_confirm_key(key) {
                return true;
            }
        }
        if self.picker.is_open() {
            if key.kind == KeyEventKind::Press
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && key.code == KeyCode::Char('c')
            {
                self.quit = true;
                return true;
            }
            if key.kind == KeyEventKind::Press
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && key.code == KeyCode::Char('k')
            {
                self.picker.close();
                search::open(self);
                return true;
            }
            let outcome = self.picker.on_key(key, now, self.width, self.height);
            for (tag, request) in outcome.asks {
                self.ask(tag, request);
            }
            if let Some((message_id, picked)) = outcome.react {
                dirty |= ui::picker::apply_reaction_choice(self, &message_id, picked);
            }
            if let Some(picked) = self.take_picker_choice() {
                dirty |= self.apply_composer_pick(picked, now);
            }
            if let Some(words) = outcome.notice {
                self.notice = Some(words);
                dirty = true;
            }
            return dirty || outcome.dirty;
        }
        if self.search.open {
            return search::handle_key(self, key, now) || dirty;
        }
        let context = self.key_context();
        let action = keys::map(key, context);
        if action == KeyAction::None {
            return dirty;
        }
        if self.notice.take().is_some() {
            dirty = true;
        }
        match action {
            KeyAction::Quit => {
                self.flush_composer_drafts(now);
                self.quit = true;
                true
            }
            KeyAction::Retry => {
                if matches!(self.connection, Connection::Failed(_)) {
                    self.connection = Connection::Starting;
                    self.restart_client = true;
                    self.watch.forget();
                    true
                } else {
                    dirty
                }
            }
            KeyAction::Back => {
                if self.open.take().is_some() {
                    self.composer.leave(now);
                    self.flush_composer_drafts(now);
                    let _ = self.read.in_flight.take();
                    self.mark_watch_dirty(now);
                    true
                } else {
                    self.nav_back(now) || dirty
                }
            }
            KeyAction::FilterNetwork(number) => {
                let next = match number {
                    None => None,
                    Some(number) => match self.network_for_number(number) {
                        Some(network) => Some(network),
                        None => return dirty,
                    },
                };
                self.set_inbox_filter(next, now) || dirty
            }
            KeyAction::SelectPrev => {
                let changed = if self.nav.is_inbox() {
                    self.select_inbox_step(-1, now)
                } else {
                    self.nav_select_step(-1, now)
                };
                changed || dirty
            }
            KeyAction::SelectNext => {
                let changed = if self.nav.is_inbox() {
                    self.select_inbox_step(1, now)
                } else {
                    self.nav_select_step(1, now)
                };
                changed || dirty
            }
            KeyAction::SelectPagePrev => {
                let step = ui::step_lines(ScrollStep::Page, self.inbox_height()) as isize;
                let changed = if self.nav.is_inbox() {
                    self.select_inbox_step(-step, now)
                } else {
                    self.nav_select_step(-step, now)
                };
                changed || dirty
            }
            KeyAction::SelectPageNext => {
                let step = ui::step_lines(ScrollStep::Page, self.inbox_height()) as isize;
                let changed = if self.nav.is_inbox() {
                    self.select_inbox_step(step, now)
                } else {
                    self.nav_select_step(step, now)
                };
                changed || dirty
            }
            KeyAction::SelectFirst => {
                let changed = if self.nav.is_inbox() {
                    self.select_inbox_to(0, now)
                } else {
                    self.nav_select_first(now)
                };
                changed || dirty
            }
            KeyAction::SelectLast => {
                let changed = if self.nav.is_inbox() {
                    let last = self.inbox.rows.len().saturating_sub(1);
                    self.select_inbox_to(last, now)
                } else {
                    self.nav_select_last(now)
                };
                changed || dirty
            }
            KeyAction::OpenSelected => {
                if !self.nav.is_inbox() {
                    self.nav_open_selected(now) || dirty
                } else if let Some(row) = self.inbox.rows.get(self.inbox.selected).cloned() {
                    self.open_conversation(row, now);
                    true
                } else {
                    dirty
                }
            }
            KeyAction::ToggleCollapse => self.nav_toggle_collapsed(now) || dirty,
            KeyAction::GoInbox => self.nav_go_inbox(now) || dirty,
            KeyAction::BrowseHome => self.nav_browse_home(now) || dirty,
            KeyAction::BrowseFolders => self.nav_browse_folders(now) || dirty,
            KeyAction::BrowseSpaces => self.nav_browse_spaces(now) || dirty,
            KeyAction::BrowseThreads => self.nav_browse_threads(now) || dirty,
            KeyAction::ScrollUp(step) => {
                let lines = ui::step_lines(step, self.message_dims().map_or(1, |(_, h)| h));
                self.scroll_messages_up(lines, now) || dirty
            }
            KeyAction::ScrollDown(step) => {
                let lines = ui::step_lines(step, self.message_dims().map_or(1, |(_, h)| h));
                self.scroll_messages_down(lines, now) || dirty
            }
            KeyAction::ScrollTop => self.scroll_messages_top(now) || dirty,
            KeyAction::ScrollBottom => self.scroll_messages_bottom(now) || dirty,
            KeyAction::ToggleSpoilers => {
                self.show_spoilers = !self.show_spoilers;
                true
            }
            KeyAction::FocusComposer => self.focus_composer(now) || dirty,
            KeyAction::Composer(action) => self.on_composer_action(action, now) || dirty,
            KeyAction::SelectMessagePrev => ui::picker::move_message_selection(self, -1) || dirty,
            KeyAction::SelectMessageNext => ui::picker::move_message_selection(self, 1) || dirty,
            KeyAction::Reply => self.begin_reply(now) || dirty,
            KeyAction::EditSelected => self.begin_edit(now) || dirty,
            KeyAction::DeleteSelected => self.ask_delete_selected(now) || dirty,
            KeyAction::RetryFailed => self.retry_failed_send(now) || dirty,
            KeyAction::OpenReactions => ui::picker::open_for_reactions(self) || dirty,
            KeyAction::OpenPalette => search::open(self) || dirty,
            KeyAction::OpenComposerPicker => self.open_composer_picker() || self.notice.is_some() || dirty,
            KeyAction::None => dirty,
        }
    }

    /// Handles one mouse event. Movement, hover, drag and button release change nothing and
    /// return false so the loop neither redraws nor writes anything.
    fn on_mouse(&mut self, mouse: MouseEvent, now: Instant) -> bool {
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.on_mouse_click(mouse.column, mouse.row, now)
            }
            MouseEventKind::Drag(MouseButton::Left) => self.on_mouse_drag(mouse.column),
            MouseEventKind::Up(MouseButton::Left) => self.on_mouse_up(),
            MouseEventKind::ScrollUp => self.on_mouse_wheel(mouse.column, mouse.row, -1, now),
            MouseEventKind::ScrollDown => self.on_mouse_wheel(mouse.column, mouse.row, 1, now),
            _ => false,
        }
    }

    /// Starts a border drag, or resets to the default widths on a double-click. A border press
    /// never reaches the panes underneath.
    fn border_press(&mut self, divider: ui::Divider, col: u16, now: Instant) -> bool {
        let double = self.last_border_click.is_some_and(|(last, at)| {
            last == divider && now.saturating_duration_since(at) <= Duration::from_millis(400)
        });
        if double {
            self.last_border_click = None;
            self.drag = None;
            let before = ui::panes_for(self);
            self.columns = crate::columns::Columns::default();
            self.save_columns = true;
            let after = ui::panes_for(self);
            return before.networks.width != after.networks.width
                || before.conversations.width != after.conversations.width
                || before.messages.width != after.messages.width;
        }
        self.last_border_click = Some((divider, now));
        let panes = ui::panes_for(self);
        self.drag = Some(ColumnDrag {
            divider,
            start_col: col,
            start_networks: panes.networks.width,
            start_conversations: panes.conversations.width,
            moved: false,
        });
        false
    }

    /// Resizes the dragged column. Returns true only when a drawn column width actually changed.
    fn on_mouse_drag(&mut self, col: u16) -> bool {
        let Some(drag) = self.drag else {
            return false;
        };
        let delta = i32::from(col) - i32::from(drag.start_col);
        let start = match drag.divider {
            ui::Divider::Networks => drag.start_networks,
            ui::Divider::Conversations => drag.start_conversations,
        };
        let target = (i32::from(start) + delta).clamp(0, i32::from(u16::MAX)) as u16;
        let mut next = self.columns;
        match drag.divider {
            ui::Divider::Networks => next.networks = target,
            ui::Divider::Conversations => next.conversations = target,
        }
        let widths = crate::columns::widths(self.width, next);
        match drag.divider {
            ui::Divider::Networks => next.networks = widths.0,
            ui::Divider::Conversations => next.conversations = widths.1,
        }
        let before = ui::panes_for(self);
        let after = ui::panes_with(self.width, self.height, next);
        let changed = before.networks.width != after.networks.width
            || before.conversations.width != after.conversations.width
            || before.messages.width != after.messages.width;
        if !changed {
            return false;
        }
        self.columns = next;
        if let Some(drag) = &mut self.drag {
            drag.moved = true;
        }
        true
    }

    /// Ends a drag; the loop writes the widths when a drag actually moved them.
    fn on_mouse_up(&mut self) -> bool {
        if let Some(drag) = self.drag.take() {
            if drag.moved {
                self.save_columns = true;
                self.last_border_click = None;
            }
        }
        false
    }

    fn on_mouse_click(&mut self, col: u16, row: u16, now: Instant) -> bool {
        let mut dirty = self.notice.take().is_some();
        self.touch_input(now);
        if self.search.open {
            return search::mouse_click(self, col, row, now) || dirty;
        }
        if self.picker.is_open() {
            if !self
                .picker
                .overlay_contains(col, row, self.width, self.height)
            {
                return dirty;
            }
            let outcome = self.picker.click(col, row, self.width, self.height);
            for (tag, request) in outcome.asks {
                self.ask(tag, request);
            }
            if let Some((message_id, picked)) = outcome.react {
                dirty |= ui::picker::apply_reaction_choice(self, &message_id, picked);
            }
            if let Some(picked) = self.take_picker_choice() {
                dirty |= self.apply_composer_pick(picked, now);
            }
            if let Some(words) = outcome.notice {
                self.notice = Some(words);
                dirty = true;
            }
            return dirty || outcome.dirty;
        }
        let panes = ui::panes_for(self);
        if panes.too_small {
            return dirty;
        }
        if let Some(divider) = ui::divider_at(&panes, col, row) {
            return self.border_press(divider, col, now) || dirty;
        }
        if point_in(panes.networks, col, row) {
            if let Some(network) = ui::sidebar::network_at(self, panes.networks, col, row) {
                let target = if self.inbox.network == Some(network) {
                    None
                } else {
                    Some(network)
                };
                return self.set_inbox_filter(target, now) || dirty;
            }
            return dirty;
        }
        if point_in(panes.conversations, col, row) {
            if self.nav.is_inbox() {
                if let Some(index) =
                    ui::sidebar::inbox_row_at(self, panes.conversations, col, row)
                {
                    let moved = self.select_inbox_to(index, now);
                    if let Some(conversation) = self.inbox.rows.get(self.inbox.selected).cloned()
                    {
                        self.open_conversation(conversation, now);
                        return true;
                    }
                    return moved || dirty;
                }
            } else if let Some(index) =
                ui::sidebar::nav_row_at(self, panes.conversations, col, row)
            {
                let changed = self.nav_click_row(index, now);
                return changed || dirty;
            }
            return dirty;
        }
        if point_in(panes.messages, col, row) {
            match ui::messages::click_target(self, panes.messages, col, row) {
                Some(ui::messages::MessageClick::Spoiler) => {
                    if !self.show_spoilers {
                        self.show_spoilers = true;
                        return true;
                    }
                    return dirty;
                }
                Some(ui::messages::MessageClick::Reaction {
                    message_id,
                    reaction,
                }) => {
                    let picked = picked_for_reaction(&reaction);
                    let changed =
                        ui::picker::apply_reaction_choice(self, &message_id, picked);
                    return changed || dirty;
                }
                Some(ui::messages::MessageClick::Select(message_id)) => {
                    if let Some(open) = &self.open {
                        let key = open.key.clone();
                        let changed = self.picker.select_message(&key, message_id);
                        return changed || dirty;
                    }
                    return dirty;
                }
                None => return dirty,
            }
        }
        if point_in(panes.composer, col, row) {
            if self.open.is_some() && !self.composer.has_confirm() {
                return self.focus_composer(now) || dirty;
            }
            return dirty;
        }
        dirty
    }

    fn on_mouse_wheel(&mut self, col: u16, row: u16, delta: isize, now: Instant) -> bool {
        const WHEEL_LINES: usize = 3;
        const WHEEL_ROWS: isize = 3;
        let mut dirty = self.notice.take().is_some();
        self.touch_input(now);
        if self.search.open {
            return search::mouse_wheel(self, col, row, delta) || dirty;
        }
        if self.picker.is_open() {
            if !self
                .picker
                .overlay_contains(col, row, self.width, self.height)
            {
                return dirty;
            }
            let outcome = self
                .picker
                .wheel(col, row, self.width, self.height, delta);
            for (tag, request) in outcome.asks {
                self.ask(tag, request);
            }
            if let Some(words) = outcome.notice {
                self.notice = Some(words);
                dirty = true;
            }
            return dirty || outcome.dirty;
        }
        let panes = ui::panes_for(self);
        if panes.too_small {
            return dirty;
        }
        if point_in(panes.conversations, col, row) {
            let step = if delta >= 0 { WHEEL_ROWS } else { -WHEEL_ROWS };
            let changed = if self.nav.is_inbox() {
                self.select_inbox_step(step, now)
            } else {
                self.nav_select_step(step, now)
            };
            return changed || dirty;
        }
        if point_in(panes.messages, col, row) {
            let changed = if delta < 0 {
                self.scroll_messages_up(WHEEL_LINES, now)
            } else {
                self.scroll_messages_down(WHEEL_LINES, now)
            };
            return changed || dirty;
        }
        dirty
    }

    fn on_focus(&mut self, focused: bool, now: Instant) -> bool {
        let next = if focused {
            FocusState::Focused
        } else {
            FocusState::Unfocused
        };
        if self.focus == next {
            return false;
        }
        self.focus = next;
        if focused {
            self.last_input = Some(now);
        } else {
            self.last_input = None;
        }
        self.mark_watch_dirty(now);
        true
    }

    fn on_resize(&mut self, width: u16, height: u16, now: Instant) -> bool {
        if self.width == width && self.height == height {
            return false;
        }
        self.width = width;
        self.height = height;
        self.picker.on_resize(width, height);
        self.clamp_inbox_scroll();
        self.clamp_open_scroll();
        self.nav_resize(now);
        self.mark_watch_dirty(now);
        self.maybe_load_inbox_more();
        self.maybe_load_older();
        true
    }

    fn apply_status_data(&mut self, data: StatusData, now: Instant) -> bool {
        let restarted = self.started != 0 && data.started != 0 && data.started != self.started;
        let reconnecting = matches!(
            self.connection,
            Connection::Starting | Connection::Reconnecting | Connection::Failed(_)
        );
        if data.started != 0 {
            self.started = data.started;
        }
        self.connection = Connection::Live {
            started: data.started,
        };
        self.networks = data.networks;
        self.accounts = data.accounts;
        self.keychain = data.keychain;
        self.media.clear_local_failures();
        self.notice = None;
        if restarted || reconnecting || !self.inbox.loaded {
            self.reload_all(now);
        }
        true
    }

    fn on_changes(&mut self, reset: bool, changes: Vec<Change>, now: Instant) -> bool {
        if reset {
            self.reload_all(now);
            return true;
        }
        let mut dirty = false;
        for change in changes {
            dirty |= self.apply_change(change, now);
        }
        dirty
    }

    fn apply_change(&mut self, change: Change, now: Instant) -> bool {
        match change {
            Change::Status => {
                self.ask(Tag::Status, Request::Status);
                false
            }
            Change::Conversation { conversation } => {
                let in_filter = self
                    .inbox
                    .network
                    .is_none_or(|network| network == conversation.network);
                let known = self.inbox.rows.iter().any(|row| row.key == conversation)
                    || self
                        .open
                        .as_ref()
                        .is_some_and(|pane| pane.key == conversation)
                    || self.nav_has_conversation(&conversation);
                if known {
                    self.ask(
                        Tag::Row {
                            key: conversation.clone(),
                        },
                        Request::Conversation { conversation },
                    );
                    false
                } else if self.inbox.loaded && in_filter {
                    self.load_inbox_first();
                    true
                } else {
                    self.nav_on_new_conversation(&conversation, now)
                }
            }
            Change::Messages { conversation } => {
                let mut request = false;
                let mut changed = false;
                if let Some(open) = &mut self.open {
                    if open.key == conversation {
                        changed = true;
                        if open.loading_newest {
                            open.refresh_newest = true;
                        } else {
                            open.loading_newest = true;
                            request = true;
                        }
                    }
                }
                if request {
                    let key = conversation.clone();
                    self.ask(
                        Tag::MessagesNewest { key: key.clone() },
                        Request::Messages {
                            conversation: key,
                            page: Page::Newest,
                            limit: PAGE_LIMIT,
                        },
                    );
                }
                changed
            }
            Change::Media { account, file } => self.media.observe(&account, &file),
            Change::Typing {
                conversation,
                typists,
            } => {
                if let Some(open) = &mut self.open {
                    if open.key == conversation {
                        let active = active_typists(typists, now);
                        if open.typists != active {
                            open.typists = active;
                            return true;
                        }
                    }
                }
                false
            }
            Change::Spaces { account } => self.nav_changes_spaces(&account, now),
            Change::Folders { account } => self.nav_changes_folders(&account, now),
            Change::Tree { space } => self.nav_changes_tree(&space, now),
            Change::People { .. } | Change::Searched { .. } => {
                search::on_people_changed(self)
            }
            _ => false,
        }
    }

    fn reload_all(&mut self, now: Instant) {
        self.load_inbox_first();
        self.nav_reload_if_browsing(now);
        if let Some((key, id)) = self.read.in_flight.take() {
            if self.read.last_sent.get(&key) == Some(&id) {
                self.read.last_sent.remove(&key);
            }
        }
        let mut request_key = None;
        if let Some(open) = &mut self.open {
            open.loading_older = false;
            open.loading_newest = true;
            open.refresh_newest = false;
            request_key = Some(open.key.clone());
        }
        if let Some(key) = request_key {
            self.ask(
                Tag::MessagesNewest { key: key.clone() },
                Request::Messages {
                    conversation: key,
                    page: Page::Newest,
                    limit: PAGE_LIMIT,
                },
            );
        }
        self.watch.forget();
        self.mark_watch_dirty(now);
    }

    fn load_inbox_first(&mut self) {
        self.inbox.epoch = self.inbox.epoch.wrapping_add(1);
        self.inbox.loading = true;
        self.inbox.loading_more = false;
        let epoch = self.inbox.epoch;
        self.ask(
            Tag::Inbox {
                offset: 0,
                append: false,
                epoch,
            },
            Request::Inbox {
                network: self.inbox.network,
                filter: InboxFilter::All,
                offset: 0,
                limit: PAGE_LIMIT,
            },
        );
    }

    fn maybe_load_inbox_more(&mut self) {
        if self.inbox.loading_more || !self.inbox.loaded {
            return;
        }
        if self.inbox.rows.len() >= usize::try_from(self.inbox.total).unwrap_or(usize::MAX) {
            return;
        }
        if self.inbox.selected + 3 < self.inbox.rows.len() {
            return;
        }
        self.inbox.loading_more = true;
        let offset = self.inbox.rows.len() as u32;
        let epoch = self.inbox.epoch;
        self.ask(
            Tag::Inbox {
                offset,
                append: true,
                epoch,
            },
            Request::Inbox {
                network: self.inbox.network,
                filter: InboxFilter::All,
                offset,
                limit: PAGE_LIMIT,
            },
        );
    }

    fn clamp_inbox_scroll(&mut self) {
        let len = self.inbox.rows.len();
        if len == 0 {
            self.inbox.selected = 0;
            self.inbox.scroll = 0;
            return;
        }
        if self.inbox.selected >= len {
            self.inbox.selected = len - 1;
        }
        let height = self.inbox_height().max(1);
        if self.inbox.scroll >= len {
            self.inbox.scroll = len - 1;
        }
        if self.inbox.selected < self.inbox.scroll {
            self.inbox.scroll = self.inbox.selected;
        }
        if self.inbox.selected >= self.inbox.scroll + height {
            self.inbox.scroll = self.inbox.selected + 1 - height;
        }
    }

    fn select_inbox_step(&mut self, delta: isize, now: Instant) -> bool {
        if self.inbox.rows.is_empty() {
            return false;
        }
        let current = self.inbox.selected.min(self.inbox.rows.len() - 1);
        let next = if delta >= 0 {
            current.saturating_add(delta as usize).min(self.inbox.rows.len() - 1)
        } else {
            current.saturating_sub(delta.unsigned_abs())
        };
        self.select_inbox_to(next, now)
    }

    pub(crate) fn select_inbox_to(&mut self, index: usize, now: Instant) -> bool {
        if self.inbox.rows.is_empty() {
            return false;
        }
        let index = index.min(self.inbox.rows.len() - 1);
        let before_selected = self.inbox.selected;
        let before_scroll = self.inbox.scroll;
        self.inbox.selected = index;
        self.clamp_inbox_scroll();
        let changed = self.inbox.selected != before_selected || self.inbox.scroll != before_scroll;
        if changed {
            self.mark_watch_dirty(now);
        }
        self.maybe_load_inbox_more();
        changed
    }

    pub(crate) fn open_conversation(&mut self, row: Conversation, now: Instant) {
        let key = row.key.clone();
        let stored_draft = row.draft.clone();
        self.composer.open(key.clone(), &stored_draft, now);
        self.picker.clear_selection();
        self.flush_composer_drafts(now);
        self.open = Some(OpenConversation {
            key: key.clone(),
            row,
            messages: Vec::new(),
            last_read: None,
            older: false,
            newer: false,
            loaded: false,
            loading_newest: true,
            refresh_newest: false,
            loading_older: false,
            offset_from_bottom: 0,
            typists: Vec::new(),
        });
        self.notice = None;
        self.show_spoilers = false;
        self.mark_watch_dirty(now);
        self.ask(
            Tag::MessagesNewest { key: key.clone() },
            Request::Messages {
                conversation: key.clone(),
                page: Page::Newest,
                limit: PAGE_LIMIT,
            },
        );
        self.ask(
            Tag::Reactions { conversation: key.clone() },
            Request::Reactions { conversation: key },
        );
    }

    /// Opens any conversation by key: a loaded row when one is known, otherwise a placeholder
    /// whose row is refreshed by `Conversation`. The palette and search can call this.
    #[allow(dead_code)]
    pub fn open_key(&mut self, key: Key, now: Instant) {
        let known = self
            .inbox
            .rows
            .iter()
            .find(|row| row.key == key)
            .cloned()
            .or_else(|| {
                self.open
                    .as_ref()
                    .filter(|pane| pane.key == key)
                    .map(|pane| pane.row.clone())
            })
            .or_else(|| {
                self.nav
                    .conversations
                    .iter()
                    .find(|row| row.key == key)
                    .cloned()
            });
        match known {
            Some(row) => self.open_conversation(row, now),
            None => {
                let row = Conversation::new(
                    key.clone(),
                    protocol::ConversationKind::Channel,
                    key.id.clone(),
                );
                self.open_conversation(row, now);
                self.ask(
                    Tag::Row { key: key.clone() },
                    Request::Conversation { conversation: key },
                );
            }
        }
    }

    fn message_line_count(&self) -> usize {
        let width = self.message_dims().map_or(1, |(w, _)| w);
        self.open.as_ref().map_or(0, |pane| {
            let opts = messages::LayoutOptions {
                show_spoilers: self.show_spoilers,
                media: Some(&self.media),
                account: Some(pane.key.account()),
            };
            messages::line_count_with(pane, width, unix_now(), &opts)
        })
    }

    fn max_message_offset(&self) -> usize {
        let Some((_, height)) = self.message_dims() else {
            return 0;
        };
        self.message_line_count().saturating_sub(height)
    }

    fn clamp_open_scroll(&mut self) {
        let max_offset = self.max_message_offset();
        if let Some(open) = &mut self.open {
            open.offset_from_bottom = open.offset_from_bottom.min(max_offset);
        }
    }

    fn scroll_messages_up(&mut self, lines: usize, now: Instant) -> bool {
        let max_offset = self.max_message_offset();
        let Some(open) = &mut self.open else {
            return false;
        };
        let before = open.offset_from_bottom;
        open.offset_from_bottom = open
            .offset_from_bottom
            .saturating_add(lines)
            .min(max_offset);
        let changed = open.offset_from_bottom != before;
        self.maybe_load_older();
        self.maybe_mark_read(now);
        changed
    }

    fn scroll_messages_down(&mut self, lines: usize, now: Instant) -> bool {
        let Some(open) = &mut self.open else {
            return false;
        };
        let before = open.offset_from_bottom;
        open.offset_from_bottom = open.offset_from_bottom.saturating_sub(lines);
        let changed = open.offset_from_bottom != before;
        self.maybe_mark_read(now);
        changed
    }

    fn scroll_messages_top(&mut self, now: Instant) -> bool {
        let max_offset = self.max_message_offset();
        let Some(open) = &mut self.open else {
            return false;
        };
        let changed = open.offset_from_bottom != max_offset;
        open.offset_from_bottom = max_offset;
        self.maybe_load_older();
        self.maybe_mark_read(now);
        changed
    }

    fn scroll_messages_bottom(&mut self, now: Instant) -> bool {
        let Some(open) = &mut self.open else {
            return false;
        };
        let changed = open.offset_from_bottom != 0;
        open.offset_from_bottom = 0;
        self.maybe_mark_read(now);
        changed
    }

    fn maybe_load_older(&mut self) {
        let Some((width, height)) = self.message_dims() else {
            return;
        };
        let mut oldest = None;
        if let Some(open) = &mut self.open {
            if !open.loaded || !open.older || open.loading_older || open.messages.is_empty() {
                return;
            }
            let opts = messages::LayoutOptions {
                show_spoilers: self.show_spoilers,
                media: Some(&self.media),
                account: Some(open.key.account()),
            };
            let total = messages::line_count_with(open, width, unix_now(), &opts);
            let max_offset = total.saturating_sub(height);
            if open.offset_from_bottom < max_offset.saturating_sub(2) {
                return;
            }
            open.loading_older = true;
            oldest = Some((open.key.clone(), open.messages[0].id.clone()));
        }
        if let Some((key, id)) = oldest {
            self.ask(
                Tag::MessagesOlder {
                    key: key.clone(),
                    anchor: id.clone(),
                },
                Request::Messages {
                    conversation: key,
                    page: Page::Before { id },
                    limit: PAGE_LIMIT,
                },
            );
        }
    }

    fn maybe_mark_read(&mut self, _now: Instant) {
        if self.focus != FocusState::Focused || self.read.in_flight.is_some() {
            return;
        }
        // The palette and the picker cover the message pane, so what is "on screen" is not
        // readable and must not be marked read.
        if self.picker.is_open() || self.search.open {
            return;
        }
        let Some((width, height)) = self.message_dims() else {
            return;
        };
        let Some(open) = &self.open else {
            return;
        };
        if !open.loaded {
            return;
        }
        let opts = messages::LayoutOptions {
            show_spoilers: self.show_spoilers,
            media: Some(&self.media),
            account: Some(open.key.account()),
        };
        let Some(newest) = messages::visible_newest_with(
            &open.messages,
            width,
            height,
            open.offset_from_bottom,
            unix_now(),
            &opts,
        ) else {
            return;
        };
        if newest.state != SendState::Sent {
            return;
        }
        let key = open.key.clone();
        let message_id = newest.id.clone();
        if self.read.last_sent.get(&key) == Some(&message_id) {
            return;
        }
        if self.read.last_sent.len() >= 256 {
            self.read.last_sent.clear();
        }
        self.read.last_sent.insert(key.clone(), message_id.clone());
        self.read.in_flight = Some((key.clone(), message_id.clone()));
        self.ask(
            Tag::MarkRead {
                key: key.clone(),
                message_id: message_id.clone(),
            },
            Request::MarkRead {
                conversation: key,
                message_id,
            },
        );
    }

    /// Attaches the terminal cell size and media worker from `main`.
    pub fn configure_media(&mut self, font: ratatui_image::FontSize, worker: std::sync::mpsc::Sender<media::Job>) {
        self.media.configure(font, worker);
    }

    /// Asks chatd for files on screen that are not on disk yet, and queues decoding for files
    /// already on disk. Only the files touching the viewport are considered.
    fn sync_media(&mut self) {
        if !self.media.has_worker() {
            return;
        }
        let Some((account, wants)) = (|| {
            let open = self.open.as_ref()?;
            if !open.loaded {
                return None;
            }
            let (width, height) = self.message_dims()?;
            let account = open.key.account();
            let now = unix_now();
            let laid = {
                let opts = messages::LayoutOptions {
                    show_spoilers: self.show_spoilers,
                    media: Some(&self.media),
                    account: Some(account.clone()),
                };
                messages::layout_with(&open.messages, width, now, &opts)
            };
            let total = laid.lines.len();
            let offset = open.offset_from_bottom.min(total.saturating_sub(height));
            let end = total.saturating_sub(offset);
            let start = end.saturating_sub(height);
            let font = self.media.font();
            let wants = messages::visible_wants(&laid, start, end, font);
            Some((account, wants))
        })() else {
            return;
        };
        let mut wants = wants;
        if self.picker.is_open() {
            let font = self.media.font();
            for (file, cols, rows, animated_gif) in
                self.picker.visible_files(self.width, self.height)
            {
                wants.push(messages::VisibleFile {
                    file,
                    cols,
                    rows,
                    size: media::fetch_size(cols, rows, font),
                    animated_gif,
                });
            }
        }
        let live = matches!(self.connection, Connection::Live { .. });
        let mut seen = std::collections::HashSet::new();
        let mut fetch_groups: HashMap<u32, Vec<String>> = HashMap::new();
        for want in wants {
            if !seen.insert((want.file.id.clone(), want.cols, want.rows, want.size)) {
                continue;
            }
            self.media.observe(&account, &want.file);
            let effective = self.media.effective(&account, &want.file);
            if effective.path.as_deref().is_some_and(|path| !path.is_empty()) {
                self.media.want_decode(
                    &account,
                    &effective,
                    want.cols,
                    want.rows,
                    want.animated_gif,
                );
            } else if effective.failed.is_none()
                && live
                && self.media.needs_fetch(&account, &effective.id, want.size)
            {
                fetch_groups
                    .entry(want.size)
                    .or_default()
                    .push(effective.id.clone());
            }
        }
        for (size, ids) in fetch_groups {
            if ids.is_empty() {
                continue;
            }
            self.media.mark_asked(&account, &ids, size);
            let tag = Tag::Fetch {
                account: account.clone(),
                ids: ids.clone(),
            };
            let request = Request::Fetch {
                account: account.clone(),
                ids,
                size: Some(size),
                retry: false,
                span: None,
            };
            self.ask(tag, request);
        }
    }

    fn on_answer(
        &mut self,
        tag: Tag,
        result: Result<Response, ClientError>,
        now: Instant,
    ) -> bool {
        if let Tag::Inbox { epoch, .. } = &tag {
            if *epoch != self.inbox.epoch {
                return false;
            }
        }
        match (tag, result) {
            (
                Tag::Status,
                Ok(Response::Status {
                    networks,
                    accounts,
                    keychain,
                    started,
                    ..
                }),
            ) => self.apply_status_data(
                StatusData {
                    networks,
                    accounts,
                    keychain,
                    started,
                },
                now,
            ),
            (
                Tag::Inbox { append, .. },
                Ok(Response::Conversations {
                    conversations,
                    total,
                    counts,
                }),
            ) => self.apply_inbox_page(append, conversations, total, counts, now),
            (
                Tag::Row { key },
                Ok(Response::Conversation { conversation }),
            ) => self.apply_row(key, conversation, now),
            (
                Tag::MessagesNewest { key },
                Ok(Response::Messages {
                    conversation,
                    messages,
                    last_read,
                    older,
                    newer,
                }),
            ) => {
                if conversation != key {
                    return false;
                }
                self.apply_newest(key, messages, last_read, older, newer, now)
            }
            (
                Tag::MessagesOlder { key, anchor },
                Ok(Response::Messages {
                    conversation,
                    messages,
                    last_read,
                    older,
                    newer,
                }),
            ) => {
                if conversation != key {
                    return false;
                }
                self.apply_older(key, anchor, messages, last_read, older, newer, now)
            }
            (Tag::Watch { conversation }, Ok(Response::Watching { typists, .. })) => {
                let active = active_typists(typists, now);
                if let Some(open) = &mut self.open {
                    if Some(&open.key) == conversation.as_ref() && open.typists != active {
                        open.typists = active;
                        return true;
                    }
                }
                false
            }
            (
                Tag::NavHome {
                    offset,
                    append,
                    epoch,
                },
                Ok(Response::Conversations {
                    conversations,
                    total,
                    counts,
                }),
            ) => self.nav_home_page(offset, append, epoch, conversations, total, counts, now),
            (Tag::NavFolders { epoch }, Ok(Response::Folders { folders })) => {
                self.nav_folders_page(epoch, folders, now)
            }
            (Tag::NavSpaces { epoch }, Ok(Response::Spaces { spaces })) => {
                self.nav_spaces_page(epoch, spaces, now)
            }
            (
                Tag::NavTree {
                    space,
                    offset,
                    append,
                    epoch,
                },
                Ok(Response::Tree {
                    space: answered,
                    groups,
                    conversations,
                    total,
                }),
            ) => self.nav_tree_page(
                space,
                answered,
                offset,
                append,
                epoch,
                groups,
                conversations,
                total,
                now,
            ),
            (
                Tag::NavThreads {
                    space,
                    offset,
                    append,
                    epoch,
                },
                Ok(Response::Conversations {
                    conversations, total, ..
                }),
            ) => self.nav_threads_page(space, offset, append, epoch, conversations, total, now),
            (
                Tag::NavTopics {
                    forum,
                    offset,
                    append,
                    epoch,
                },
                Ok(Response::Conversations {
                    conversations, total, ..
                }),
            ) => self.nav_topics_page(forum, offset, append, epoch, conversations, total, now),
            (Tag::NavCollapse { .. }, Ok(Response::Ok)) => false,
            (Tag::MarkRead { .. }, Ok(Response::Ok)) => {
                self.read.in_flight = None;
                self.maybe_mark_read(now);
                false
            }
            (
                Tag::Send {
                    conversation,
                    client_id,
                },
                Ok(Response::Sent { .. } | Response::Ok),
            ) => self.composer_send_succeeded(&conversation, &client_id, now),
            (Tag::Retry { .. }, Ok(Response::Sent { .. } | Response::Ok)) => false,
            (Tag::Discard { conversation, .. }, Ok(Response::Ok)) => {
                self.composer_discard_succeeded(&conversation)
            }
            (
                Tag::Edit {
                    conversation,
                    message_id,
                },
                Ok(Response::Ok),
            ) => self.composer_edit_succeeded(&conversation, &message_id, now),
            (
                Tag::Delete {
                    conversation,
                    message_id,
                },
                Ok(Response::Ok),
            ) => {
                self.composer_delete_succeeded(&conversation, &message_id);
                false
            }
            (Tag::Draft { .. }, Ok(Response::Ok)) | (Tag::Typing { .. }, Ok(Response::Ok)) => {
                false
            }
            (
                Tag::Reactions { conversation },
                Ok(Response::Reactions {
                    conversation: answered,
                    rules,
                }),
            ) => {
                if answered != conversation {
                    return false;
                }
                let asks = self.picker.set_rules(conversation, rules);
                for (tag, request) in asks {
                    self.ask(tag, request);
                }
                true
            }
            (Tag::React { .. }, Ok(Response::Ok)) => false,
            (Tag::Reactions { .. }, Ok(Response::Error { .. })) => false,
            (
                Tag::Catalog { kind, token, append },
                Ok(Response::Catalog { items, cursor }),
            ) => {
                let outcome = self.picker.catalog_answer(kind, token, append, items, cursor);
                for (tag, request) in outcome.asks {
                    self.ask(tag, request);
                }
                outcome.dirty
            }
            (
                Tag::Catalog { kind, token, .. },
                Ok(Response::Error { code, detail }),
            ) => {
                let words = error_words("load the picker", code, &detail);
                self.picker.catalog_failed(kind, token, words.clone());
                self.notice = Some(words);
                true
            }
            (Tag::Fetch { account, .. }, Ok(Response::Media { files })) => {
                let mut changed = false;
                for file in &files {
                    changed |= self.media.observe(&account, file);
                }
                changed
            }
            (Tag::Find { seq }, Ok(Response::Conversations { conversations, .. })) => {
                search::on_find(self, seq, conversations)
            }
            (Tag::People { seq }, Ok(Response::People { people, .. })) => {
                search::on_people(self, seq, people)
            }
            (
                Tag::Search { seq, network },
                Ok(Response::MessageHits {
                    hits,
                    not_searched,
                    total,
                    ..
                }),
            ) => search::on_search(self, seq, network, hits, not_searched, total),
            (Tag::StartDirect { .. }, Ok(Response::Conversation { conversation })) => {
                search::on_started(self, conversation, now)
            }
            (
                Tag::MessagesAround { key, message_id },
                Ok(Response::Messages {
                    conversation,
                    messages,
                    last_read,
                    older,
                    newer,
                }),
            ) => {
                if conversation != key {
                    return false;
                }
                search::on_around(
                    self, key, message_id, messages, last_read, older, newer,
                )
            }
            (Tag::ComposerEmoji { account }, Ok(Response::Catalog { items, .. })) => {
                self.composer_customs_loaded(&account, items)
            }
            (tag, Ok(Response::Error { code, detail })) => {
                let words = error_words(action_of(&tag), code, &detail);
                if let Tag::React { conversation, .. } = &tag {
                    self.picker.forget_rules(conversation);
                }
                self.fail_tag(&tag, true);
                self.notice = Some(words);
                true
            }
            (tag, Err(err)) => self.answer_failed(tag, err),
            (Tag::Status, Ok(_)) => {
                self.connection = Connection::Failed(Stopped::OtherVersion);
                true
            }
            (_, Ok(_)) => {
                self.connection = Connection::Failed(Stopped::OtherVersion);
                true
            }
        }
    }

    fn answer_failed(&mut self, tag: Tag, err: ClientError) -> bool {
        let gone = matches!(err, ClientError::Gone);
        let words = err.words(action_of(&tag));
        if let Tag::Catalog { kind, token, .. } = &tag {
            self.picker.catalog_failed(*kind, *token, words.clone());
        }
        if let Tag::React { conversation, .. } = &tag {
            self.picker.forget_rules(conversation);
        }
        let silent = matches!(&tag, Tag::Reactions { .. });
        self.fail_tag(&tag, gone);
        if gone || silent {
            return false;
        }
        self.notice = Some(words);
        true
    }

    fn fail_tag(&mut self, tag: &Tag, _gone: bool) {
        match tag {
            Tag::Inbox { append, .. } => {
                if *append {
                    self.inbox.loading_more = false;
                } else {
                    self.inbox.loading = false;
                }
            }
            Tag::MessagesNewest { key } => {
                if let Some(open) = &mut self.open {
                    if open.key == *key {
                        open.loading_newest = false;
                        open.refresh_newest = false;
                    }
                }
            }
            Tag::MessagesOlder { key, .. } => {
                if let Some(open) = &mut self.open {
                    if open.key == *key {
                        open.loading_older = false;
                    }
                }
            }
            Tag::Fetch { account, ids } => self.media.fetch_failed(account, ids),
            Tag::Row { .. } | Tag::Status | Tag::Watch { .. } => {}
            Tag::NavHome { .. }
            | Tag::NavFolders { .. }
            | Tag::NavSpaces { .. }
            | Tag::NavTree { .. }
            | Tag::NavThreads { .. }
            | Tag::NavTopics { .. }
            | Tag::NavCollapse { .. } => self.nav_fail(tag),
            Tag::Send {
                conversation,
                client_id,
            }
            | Tag::Retry {
                conversation,
                client_id,
            } => self.composer_send_failed(conversation, client_id),
            Tag::Edit {
                conversation,
                message_id,
            } => self.composer_edit_failed(conversation, message_id),
            Tag::Discard { .. } | Tag::Draft { .. } | Tag::Typing { .. } | Tag::Delete { .. } => {}
            Tag::React { .. } | Tag::Reactions { .. } | Tag::Catalog { .. } => {}
            Tag::ComposerEmoji { .. } => {}
            Tag::Find { .. }
            | Tag::People { .. }
            | Tag::Search { .. }
            | Tag::StartDirect { .. }
            | Tag::MessagesAround { .. } => search::on_failed(self, tag),
            Tag::MarkRead { .. } => {
                if let Some((key, id)) = self.read.in_flight.take() {
                    if self.read.last_sent.get(&key) == Some(&id) {
                        self.read.last_sent.remove(&key);
                    }
                }
            }
        }
    }

    fn apply_inbox_page(
        &mut self,
        append: bool,
        conversations: Vec<Conversation>,
        total: u32,
        counts: InboxCounts,
        now: Instant,
    ) -> bool {
        self.inbox.total = total;
        self.inbox.counts = counts;
        if append {
            self.inbox.loading_more = false;
            for row in conversations {
                if !self.inbox.rows.iter().any(|known| known.key == row.key) {
                    self.inbox.rows.push(row);
                }
            }
        } else {
            self.inbox.loading = false;
            self.inbox.loaded = true;
            let selected = self
                .inbox
                .rows
                .get(self.inbox.selected)
                .map(|row| row.key.clone());
            self.inbox.rows = conversations;
            self.inbox.selected = selected
                .and_then(|key| self.inbox.rows.iter().position(|row| row.key == key))
                .unwrap_or(0);
            self.inbox.scroll = 0;
        }
        self.clamp_inbox_scroll();
        if let Some(open) = &mut self.open {
            if let Some(row) = self
                .inbox
                .rows
                .iter()
                .find(|row| row.key == open.key)
            {
                open.row = row.clone();
            }
        }
        self.mark_watch_dirty(now);
        self.maybe_load_inbox_more();
        true
    }

    fn apply_row(&mut self, key: Key, conversation: Conversation, now: Instant) -> bool {
        let mut changed = false;
        let mut stored_draft = None;
        let in_filter = self
            .inbox
            .network
            .is_none_or(|network| network == key.network);
        if let Some(row) = self
            .inbox
            .rows
            .iter_mut()
            .find(|row| row.key == key)
        {
            *row = conversation.clone();
            changed = true;
        } else if self.inbox.loaded && in_filter {
            self.load_inbox_first();
            changed = true;
        }
        if let Some(open) = &mut self.open {
            if open.key == key {
                open.row = conversation.clone();
                stored_draft = Some(open.row.draft.clone());
                changed = true;
            }
        }
        if self.nav_apply_row(&key, &conversation) {
            changed = true;
        }
        if let Some(draft) = stored_draft {
            self.composer.adopt_stored_draft(&key, &draft);
        }
        if changed {
            self.clamp_inbox_scroll();
            self.mark_watch_dirty(now);
        }
        changed
    }

    /// Replaces pending/failed rows that a settled message's `client_id` names in the
    /// selected message and the composer's reply/edit targets.
    pub(crate) fn remap_message_references(&mut self, key: &Key, replaced: &HashMap<String, String>) {
        if replaced.is_empty() {
            return;
        }
        self.picker.remap_selected_message(key, replaced);
        self.composer_remap_targets(key, replaced);
    }

    pub(crate) fn apply_newest(
        &mut self,
        key: Key,
        page: Vec<Message>,
        last_read: Option<String>,
        older: bool,
        newer: bool,
        now: Instant,
    ) -> bool {
        let (width, height) = self.message_dims().unwrap_or((1, 1));
        let unix = unix_now();
        let old_total = self.open.as_ref().filter(|open| open.key == key).map_or(0, |open| {
            let opts = messages::LayoutOptions {
                show_spoilers: self.show_spoilers,
                media: Some(&self.media),
                account: Some(open.key.account()),
            };
            messages::line_count_with(open, width, unix, &opts)
        });
        let show_spoilers = self.show_spoilers;
        let account = key.account();
        let outcome = {
            let Some(open) = &mut self.open else {
                return false;
            };
            if open.key != key {
                return false;
            }
            let was_loaded = open.loaded;
            let held = std::mem::take(&mut open.messages);
            let Some(merged) = crate::message_merge::merge(
                held,
                open.older,
                open.newer,
                &Page::Newest,
                page,
                older,
                newer,
            ) else {
                return false;
            };
            let opts = messages::LayoutOptions {
                show_spoilers,
                media: Some(&self.media),
                account: Some(account.clone()),
            };
            let new_total = messages::layout_with(&merged.messages, width, unix, &opts).lines.len();
            if was_loaded && open.offset_from_bottom > 0 && new_total != old_total {
                if new_total > old_total {
                    open.offset_from_bottom += new_total - old_total;
                } else {
                    open.offset_from_bottom = open
                        .offset_from_bottom
                        .saturating_sub(old_total - new_total);
                }
            }
            open.messages = merged.messages;
            open.last_read = last_read;
            open.loaded = true;
            open.older = merged.older;
            open.newer = merged.newer;
            open.loading_newest = false;
            let ask_again = open.refresh_newest;
            open.refresh_newest = false;
            let opts = messages::LayoutOptions {
                show_spoilers,
                media: Some(&self.media),
                account: Some(account),
            };
            let total = messages::line_count_with(open, width, unix, &opts);
            open.offset_from_bottom = open
                .offset_from_bottom
                .min(total.saturating_sub(height));
            if ask_again {
                open.loading_newest = true;
            }
            (ask_again, merged.replaced)
        };
        let (ask_again, replaced) = outcome;
        self.remap_message_references(&key, &replaced);
        if ask_again {
            self.ask(
                Tag::MessagesNewest { key: key.clone() },
                Request::Messages {
                    conversation: key,
                    page: Page::Newest,
                    limit: PAGE_LIMIT,
                },
            );
        }
        self.maybe_load_older();
        self.maybe_mark_read(now);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_older(
        &mut self,
        key: Key,
        anchor: String,
        page: Vec<Message>,
        last_read: Option<String>,
        older: bool,
        newer: bool,
        now: Instant,
    ) -> bool {
        let (width, height) = self.message_dims().unwrap_or((1, 1));
        let unix = unix_now();
        let old_total = self.open.as_ref().filter(|open| open.key == key).map_or(0, |open| {
            let opts = messages::LayoutOptions {
                show_spoilers: self.show_spoilers,
                media: Some(&self.media),
                account: Some(open.key.account()),
            };
            messages::line_count_with(open, width, unix, &opts)
        });
        let show_spoilers = self.show_spoilers;
        let account = key.account();
        let outcome = {
            let Some(open) = &mut self.open else {
                return false;
            };
            if open.key != key {
                return false;
            }
            let was_loaded = open.loaded;
            if !open.messages.iter().any(|message| message.id == anchor) {
                open.loading_older = false;
                return false;
            }
            let held = std::mem::take(&mut open.messages);
            let Some(merged) = crate::message_merge::merge(
                held,
                open.older,
                open.newer,
                &Page::Before { id: anchor },
                page,
                older,
                newer,
            ) else {
                open.loading_older = false;
                return false;
            };
            let opts = messages::LayoutOptions {
                show_spoilers,
                media: Some(&self.media),
                account: Some(account),
            };
            let new_total = messages::layout_with(&merged.messages, width, unix, &opts).lines.len();
            if was_loaded && open.offset_from_bottom > 0 && new_total != old_total {
                if new_total > old_total {
                    open.offset_from_bottom += new_total - old_total;
                } else {
                    open.offset_from_bottom = open
                        .offset_from_bottom
                        .saturating_sub(old_total - new_total);
                }
            }
            let total = new_total;
            open.offset_from_bottom = open
                .offset_from_bottom
                .min(total.saturating_sub(height));
            open.messages = merged.messages;
            if let Some(last_read) = last_read {
                open.last_read = Some(last_read);
            }
            open.older = merged.older;
            open.newer = merged.newer;
            open.loading_older = false;
            merged.replaced
        };
        self.remap_message_references(&key, &outcome);
        self.maybe_mark_read(now);
        true
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

fn active_typists(typists: Vec<Typist>, now: Instant) -> Vec<ActiveTypist> {
    let now_unix = unix_now();
    typists
        .into_iter()
        .filter_map(|typist| {
            let left = typist.until.saturating_sub(now_unix);
            (left > 0).then(|| ActiveTypist {
                until: now + Duration::from_secs(left as u64),
                typist,
            })
        })
        .collect()
}

fn point_in(rect: ratatui::layout::Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x + rect.width
        && row >= rect.y
        && row < rect.y + rect.height
}

fn picked_for_reaction(reaction: &protocol::Reaction) -> ui::picker::Picked {
    if reaction.emoji.starts_with(':') {
        ui::picker::Picked::Custom {
            name: reaction.emoji.clone(),
            id: reaction
                .file
                .as_ref()
                .map(|file| file.id.clone())
                .unwrap_or_default(),
            animated: false,
        }
    } else {
        ui::picker::Picked::Emoji(reaction.emoji.clone())
    }
}

fn action_of(tag: &Tag) -> &'static str {
    match tag {
        Tag::Status => "check the connection",
        Tag::Inbox { .. } => "load conversations",
        Tag::Row { .. } => "load that conversation",
        Tag::MessagesNewest { .. } => "load messages",
        Tag::MessagesOlder { .. } => "load earlier messages",
        Tag::Watch { .. } => "watch the open chats",
        Tag::MarkRead { .. } => "mark that read",
        Tag::NavHome { .. } => "load that network home",
        Tag::NavFolders { .. } => "load folders",
        Tag::NavSpaces { .. } => "load spaces",
        Tag::NavTree { .. } => "load that space",
        Tag::NavThreads { .. } => "load threads",
        Tag::NavTopics { .. } => "load forum topics",
        Tag::NavCollapse { .. } => "update that group",
        Tag::Send { .. } => "send that message",
        Tag::Retry { .. } => "send that message again",
        Tag::Discard { .. } => "discard that message",
        Tag::Draft { .. } => "save the draft",
        Tag::Typing { .. } => "show that you are typing",
        Tag::Edit { .. } => "save that edit",
        Tag::Delete { .. } => "delete that message",
        Tag::React { .. } => "react to that message",
        Tag::Reactions { .. } => "check what reactions this chat takes",
        Tag::Catalog { .. } => "load the picker",
        Tag::ComposerEmoji { .. } => "load the custom emoji",
        Tag::Fetch { .. } => "load that picture",
        Tag::Find { .. } => "find conversations",
        Tag::People { .. } => "find people",
        Tag::Search { .. } => "search messages",
        Tag::StartDirect { .. } => "start that conversation",
        Tag::MessagesAround { .. } => "load messages around that message",
    }
}

pub fn error_words(action: &str, code: ErrorCode, detail: &str) -> String {
    match code {
        ErrorCode::TooLarge => "That was too much to load at once. Try a smaller part.".to_owned(),
        ErrorCode::Unsupported if detail.is_empty() => {
            "Parts of tinyclient are different versions. Quit and reopen tinyclient.".to_owned()
        }
        ErrorCode::Offline if !detail.is_empty() => detail.to_owned(),
        _ if !detail.is_empty() => detail.to_owned(),
        _ => format!("Couldn't {action}. Try again."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use protocol::{ConversationKind, Network};

    fn key_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn conversation(title: &str) -> Conversation {
        conversation_on(Network::Discord, title)
    }

    fn conversation_on(network: Network, title: &str) -> Conversation {
        let account = protocol::AccountKey {
            network,
            account: "1".into(),
        };
        Conversation::new(
            Key::new(&account, title),
            ConversationKind::Direct,
            title,
        )
    }

    fn account(network: Network) -> AccountStatus {
        AccountStatus {
            key: protocol::AccountKey {
                network,
                account: "1".into(),
            },
            name: String::new(),
            link: protocol::Link::Connected,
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

    #[test]
    fn option_filter_requests_the_network_and_keeps_the_open_conversation() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Slack), account(Network::Discord)];
        let discord = conversation_on(Network::Discord, "General");
        let slack = conversation_on(Network::Slack, "Random");
        let slack_key = slack.key.clone();
        app.inbox.rows = vec![discord.clone(), slack.clone()];
        app.inbox.total = 2;
        app.inbox.loaded = true;
        app.inbox.selected = 1;
        app.inbox.scroll = 1;
        app.open_conversation(slack.clone(), now);
        let _ = app.drain_requests();
        let old_epoch = app.inbox.epoch;

        app.update(
            Msg::Key(key_event(KeyCode::Char('1'), KeyModifiers::ALT)),
            now,
        );
        assert_eq!(app.inbox.network, Some(Network::Discord));
        assert!(app.inbox.rows.is_empty());
        assert_eq!(app.inbox.selected, 0);
        assert_eq!(app.inbox.scroll, 0);
        assert!(!app.inbox.loaded);
        assert!(app.inbox.loading);
        assert_eq!(app.open.as_ref().map(|pane| pane.key.clone()), Some(slack_key.clone()));
        let requests = app.drain_requests();
        let ask = requests
            .iter()
            .find(|ask| matches!(ask.request, Request::Inbox { .. }))
            .expect("filtered inbox request");
        assert!(matches!(
            ask.request,
            Request::Inbox {
                network: Some(Network::Discord),
                filter: InboxFilter::All,
                offset: 0,
                ..
            }
        ));
        assert!(matches!(
            &ask.tag,
            Tag::Inbox { epoch, append: false, .. } if *epoch > old_epoch
        ));

        // A late answer from the replaced filter is ignored.
        app.on_answer(
            Tag::Inbox {
                offset: 0,
                append: false,
                epoch: old_epoch,
            },
            Ok(Response::Conversations {
                conversations: vec![slack.clone()],
                total: 1,
                counts: InboxCounts::default(),
            }),
            now,
        );
        assert!(app.inbox.rows.is_empty());
        assert!(!app.inbox.loaded);

        let current_tag = ask.tag.clone();
        app.on_answer(
            current_tag,
            Ok(Response::Conversations {
                conversations: vec![discord.clone()],
                total: 1,
                counts: InboxCounts::default(),
            }),
            now,
        );
        assert_eq!(app.inbox.rows.len(), 1);
        assert_eq!(app.inbox.rows[0].key, discord.key);
        assert!(app.inbox.loaded);
        let _ = app.drain_requests();

        app.on_timer(now + WATCH_LATEST + Duration::from_secs(1));
        let asks = app.drain_requests();
        let watch = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Watch(watching) => Some(watching.clone()),
                _ => None,
            })
            .expect("watch update after filter change");
        assert_eq!(watch.rows, vec![discord.key.clone()]);
        assert_eq!(watch.conversation, Some(slack_key));
    }

    #[test]
    fn composed_option_digits_plain_digits_and_clear_filter() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord), account(Network::Slack)];
        app.inbox.rows = vec![
            conversation_on(Network::Discord, "General"),
            conversation_on(Network::Slack, "Random"),
        ];
        app.inbox.loaded = true;

        // US Option+2 arrives as the composed character ™.
        app.update(Msg::Key(key_event(KeyCode::Char('™'), KeyModifiers::NONE)), now);
        assert_eq!(app.inbox.network, Some(Network::Slack));
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Inbox { .. }))
            .expect("slack filter request");
        assert!(matches!(
            ask.request,
            Request::Inbox {
                network: Some(Network::Slack),
                ..
            }
        ));
        let tag = ask.tag.clone();

        // Same filter again does nothing; a number with no network does nothing either.
        app.update(Msg::Key(key_event(KeyCode::Char('2'), KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Char('9'), KeyModifiers::ALT)), now);
        assert_eq!(app.inbox.network, Some(Network::Slack));
        assert!(app.drain_requests().is_empty());

        // The filtered answer pages with the same network filter.
        app.on_answer(
            tag,
            Ok(Response::Conversations {
                conversations: vec![conversation_on(Network::Slack, "Random")],
                total: 5,
                counts: InboxCounts::default(),
            }),
            now,
        );
        let asks = app.drain_requests();
        let more = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Inbox { offset: 1, .. }))
            .expect("filtered next page");
        assert!(matches!(
            more.request,
            Request::Inbox {
                network: Some(Network::Slack),
                offset: 1,
                ..
            }
        ));
        assert!(matches!(&more.tag, Tag::Inbox { append: true, .. }));

        // Plain 0 is the fallback for Option+0 and clears the filter.
        app.update(Msg::Key(key_event(KeyCode::Char('0'), KeyModifiers::NONE)), now);
        assert_eq!(app.inbox.network, None);
        assert!(app.inbox.rows.is_empty());
        let asks = app.drain_requests();
        let clear = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Inbox { .. }))
            .expect("clear filter request");
        assert!(matches!(
            clear.request,
            Request::Inbox {
                network: None,
                offset: 0,
                ..
            }
        ));
    }

    #[test]
    fn live_updates_respect_the_inbox_filter() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord), account(Network::Slack)];
        let discord = conversation_on(Network::Discord, "General");
        let slack = conversation_on(Network::Slack, "Random");
        app.update(
            Msg::Key(key_event(KeyCode::Char('1'), KeyModifiers::ALT)),
            now,
        );
        let asks = app.drain_requests();
        let tag = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Inbox { .. }))
            .unwrap()
            .tag
            .clone();
        app.on_answer(
            tag,
            Ok(Response::Conversations {
                conversations: vec![discord.clone()],
                total: 1,
                counts: InboxCounts::default(),
            }),
            now,
        );
        let _ = app.drain_requests();
        let epoch = app.inbox.epoch;

        // A conversation on another network is outside the filter and costs no request.
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![Change::Conversation {
                    conversation: slack.key.clone(),
                }],
            },
            now,
        );
        assert!(app.drain_requests().is_empty());
        assert_eq!(app.inbox.epoch, epoch);

        // A new conversation inside the filter reloads the filtered first page.
        let new_discord = conversation_on(Network::Discord, "New channel");
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![Change::Conversation {
                    conversation: new_discord.key.clone(),
                }],
            },
            now,
        );
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Inbox { .. }))
            .expect("filtered reload");
        assert!(matches!(
            ask.request,
            Request::Inbox {
                network: Some(Network::Discord),
                offset: 0,
                ..
            }
        ));
    }

    #[test]
    fn mark_read_needs_focus_open_and_a_visible_message() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("Yusuf");
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row.clone(), now);
        let key = row.key.clone();
        app.on_answer(
            Tag::MessagesNewest { key: key.clone() },
            Ok(Response::Messages {
                conversation: key.clone(),
                messages: vec![Message::plain("m1", "Yusuf", "hello", 1, false)],
                last_read: None,
                older: false,
                newer: false,
            }),
            now,
        );
        // Focus unknown until the terminal tells us: never send MarkRead.
        app.update(
            Msg::Focus(false),
            now,
        );
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.tag, Tag::MarkRead { .. })));

        app.update(Msg::Focus(true), now);
        let requests = app.drain_requests();
        assert!(requests.iter().any(|ask| matches!(&ask.tag, Tag::MarkRead { key: k, message_id } if *k == key && message_id == "m1")));

        // The answer is in flight; the same message is not sent again.
        app.on_answer(
            Tag::MarkRead { key: key.clone(), message_id: "m1".into() },
            Ok(Response::Ok),
            now,
        );
        assert!(app.drain_requests().is_empty());

        // Losing focus stops new reads.
        app.update(Msg::Focus(false), now);
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.tag, Tag::MarkRead { .. })));
    }

    #[test]
    fn a_newer_message_is_read_only_while_focused() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("Yusuf");
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row.clone(), now);
        let key = row.key.clone();
        app.apply_newest(
            key.clone(),
            vec![Message::plain("m1", "Yusuf", "hello", 1, false)],
            None,
            false,
            false,
            now,
        );
        app.update(Msg::Focus(true), now);
        let _ = app.drain_requests();
        app.on_answer(
            Tag::MarkRead { key: key.clone(), message_id: "m1".into() },
            Ok(Response::Ok),
            now,
        );
        let _ = app.drain_requests();
        // New live message while focused and at the bottom: read it.
        app.apply_newest(
            key.clone(),
            vec![
                Message::plain("m1", "Yusuf", "hello", 1, false),
                Message::plain("m2", "Yusuf", "live", 2, false),
            ],
            None,
            false,
            false,
            now,
        );
        app.maybe_mark_read(now);
        assert!(app
            .drain_requests()
            .iter()
            .any(|ask| matches!(&ask.tag, Tag::MarkRead { message_id, .. } if message_id == "m2")));
    }

    #[test]
    fn scrolling_up_to_the_top_asks_for_an_older_page() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("General");
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row.clone(), now);
        let key = row.key.clone();
        let page: Vec<Message> = (0..40)
            .map(|n| Message::plain(n.to_string(), "Ada", format!("line {n}"), n as i64, false))
            .collect();
        app.apply_newest(key.clone(), page, None, true, false, now);
        let _ = app.drain_requests();
        app.scroll_messages_top(now);
        let requests = app.drain_requests();
        assert!(requests.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: Page::Before { id }, .. }
                if *conversation == key && id == "0"
        )));
    }

    #[test]
    fn a_restart_or_reset_reloads_the_inbox_and_open_conversation() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("General");
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row.clone(), now);
        let _ = app.drain_requests();
        app.connection = Connection::Live { started: 1 };
        app.started = 1;
        app.apply_status_data(
            StatusData {
                networks: Vec::new(),
                accounts: Vec::new(),
                keychain: Keychain::default(),
                started: 2,
            },
            now,
        );
        let requests = app.drain_requests();
        assert!(requests.iter().any(|ask| matches!(ask.request, Request::Inbox { offset: 0, .. })));
        assert!(requests.iter().any(|ask| matches!(ask.request, Request::Messages { page: Page::Newest, .. })));
    }

    #[test]
    fn paging_and_mark_read_account_for_separator_name_and_blank_lines() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("General");
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row.clone(), now);
        let key = row.key.clone();
        app.update(Msg::Focus(true), now);
        let _ = app.drain_requests();
        let page: Vec<Message> = (0..30)
            .map(|n| {
                let text = format!("message {n} with enough words to wrap onto another line");
                let sender = if n % 2 == 0 { "Ada" } else { "Bob" };
                let mut message = Message::plain(n.to_string(), sender, text, n as i64, false);
                message.sender.id = sender.to_lowercase();
                message
            })
            .collect();
        app.apply_newest(key.clone(), page.clone(), None, true, false, now);
        let requests = app.drain_requests();
        let initial = requests
            .iter()
            .find_map(|ask| match &ask.tag {
                Tag::MarkRead { message_id, .. } => Some(message_id.clone()),
                _ => None,
            })
            .expect("newest visible message is marked read");
        assert_eq!(initial, "29");
        app.on_answer(
            Tag::MarkRead {
                key: key.clone(),
                message_id: initial,
            },
            Ok(Response::Ok),
            now,
        );
        let _ = app.drain_requests();

        let (width, height) = app.message_dims().unwrap();
        let total = messages::line_count(app.open.as_ref().unwrap(), width, unix_now());
        let expected_top = messages::visible_newest(
            &page,
            width,
            height,
            total.saturating_sub(height),
            unix_now(),
        )
        .unwrap()
        .id
        .clone();
        app.scroll_messages_top(now);
        assert_eq!(
            app.open.as_ref().unwrap().offset_from_bottom,
            total.saturating_sub(height)
        );
        assert_ne!(expected_top, "29");
        let requests = app.drain_requests();
        let at_top = requests
            .iter()
            .find_map(|ask| match &ask.tag {
                Tag::MarkRead { message_id, .. } => Some(message_id.clone()),
                _ => None,
            })
            .expect("top visible message is marked read");
        assert_eq!(at_top, expected_top);
    }

    fn image_attachment(id: &str, width: u32, height: u32) -> protocol::Attachment {
        let mut file = protocol::MediaFile::new(id, protocol::MediaKind::Image);
        file.width = width;
        file.height = height;
        protocol::Attachment::new(format!("{id}.png"), file)
    }

    fn open_with_messages(app: &mut App, messages: Vec<protocol::Message>, now: Instant) -> Key {
        let row = conversation("Ada");
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.connection = Connection::Live { started: 1 };
        app.open_conversation(row.clone(), now);
        let key = row.key.clone();
        app.apply_newest(key.clone(), messages, None, false, false, now);
        let _ = app.drain_requests();
        key
    }

    #[test]
    fn only_on_screen_images_are_fetched_and_a_spoiler_waits_until_revealed() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let (tx, _rx) = std::sync::mpsc::channel();
        app.configure_media(media::DEFAULT_FONT, tx);
        let mut hidden = Message::plain("m1", "Ada", "look", 1, false);
        hidden.attachments = vec![image_attachment("p1", 400, 300)];
        hidden.attachments[0].spoiler = true;
        let mut below: Vec<Message> = (0..40)
            .map(|n| Message::plain(format!("t{n}"), "Ada", format!("line {n}"), 2 + n as i64, false))
            .collect();
        let mut messages = vec![hidden];
        messages.append(&mut below);
        open_with_messages(&mut app, messages, now);
        app.sync_media();
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::Fetch { .. })));

        app.show_spoilers = true;
        app.sync_media();
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::Fetch { .. })));
        // Scroll to the top, where the revealed image is on screen.
        app.scroll_messages_top(now);
        app.sync_media();
        let asks = app.drain_requests();
        let fetch = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Fetch { .. }))
            .expect("visible image fetched");
        assert!(matches!(
            &fetch.request,
            Request::Fetch { ids, size: Some(size), retry: false, span: None, .. }
                if ids == &vec!["p1".to_owned()] && *size > 0
        ));
        assert!(matches!(&fetch.tag, Tag::Fetch { ids, .. } if ids == &vec!["p1".to_owned()]));
    }

    #[test]
    fn fetch_answer_and_media_change_queue_decoding_for_files_on_disk() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let (tx, rx) = std::sync::mpsc::channel();
        app.configure_media(media::DEFAULT_FONT, tx);
        let mut message = Message::plain("m1", "Ada", "look", 1, false);
        message.attachments = vec![image_attachment("p1", 400, 300)];
        open_with_messages(&mut app, vec![message], now);
        app.sync_media();
        let asks = app.drain_requests();
        let fetch = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Fetch { .. }))
            .expect("fetch request");
        let Tag::Fetch { account, ids } = fetch.tag.clone() else {
            panic!("fetch tag");
        };
        app.on_answer(
            Tag::Fetch { account: account.clone(), ids: ids.clone() },
            Ok(Response::Media {
                files: vec![{
                    let mut file = protocol::MediaFile::new("p1", protocol::MediaKind::Image);
                    file.width = 400;
                    file.height = 300;
                    file.path = Some("/tmp/p1.png".into());
                    file
                }],
            }),
            now,
        );
        app.sync_media();
        let job = rx.recv_timeout(Duration::from_secs(1)).expect("decode job queued");
        let (id, cols, rows, gif) = job.parts();
        assert_eq!(id, "p1");
        assert!(cols > 0 && rows > 0);
        assert!(!gif);

        // A Change::Media updates the stored path and failure state.
        let mut failed = protocol::MediaFile::new("p1", protocol::MediaKind::Image);
        failed.failed = Some("Offline".into());
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![Change::Media { account, file: failed },
                ],
            },
            now,
        );
        let effective = app.media.effective(&app_account(&app), &protocol::MediaFile::new("p1", protocol::MediaKind::Image));
        assert_eq!(effective.failed.as_deref(), Some("Offline"));
    }

    fn app_account(app: &App) -> protocol::AccountKey {
        app.open.as_ref().unwrap().key.account()
    }

    #[test]
    fn keys_move_the_inbox_selection_and_open() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.inbox.rows = vec![conversation("A"), conversation("B")];
        app.inbox.loaded = true;
        app.update(
            Msg::Key(key_event(KeyCode::Char('j'), KeyModifiers::NONE)),
            now,
        );
        assert_eq!(app.inbox.selected, 1);
        app.update(
            Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)),
            now,
        );
        assert!(app.open.is_some());
        app.update(
            Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );
        assert!(app.open.is_none());
    }

    #[test]
    fn mark_read_is_not_sent_while_palette_or_picker_covers_messages() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        app.accounts = vec![account(Network::Discord)];
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let _ = app.drain_requests();

        // The palette covers the message pane: loading messages must not mark read.
        app.update(
            Msg::Key(key_event(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(app.search.open);
        let _ = app.drain_requests();
        app.update(
            Msg::Answer {
                tag: Tag::MessagesNewest { key: key.clone() },
                result: Ok(Box::new(Response::Messages {
                    conversation: key.clone(),
                    messages: vec![Message::plain("m1", "Ada", "hello", 1, false)],
                    last_read: None,
                    older: false,
                    newer: false,
                })),
            },
            now,
        );
        let asks = app.drain_requests();
        assert!(
            asks.iter().all(|ask| !matches!(ask.tag, Tag::MarkRead { .. })),
            "MarkRead must wait while the palette covers the message pane"
        );
        // Closing the palette lets the visible message be marked read.
        app.update(
            Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.tag,
            Tag::MarkRead { key: k, message_id } if *k == key && message_id == "m1"
        )));
        app.update(
            Msg::Answer {
                tag: Tag::MarkRead {
                    key: key.clone(),
                    message_id: "m1".into(),
                },
                result: Ok(Box::new(Response::Ok)),
            },
            now,
        );
        let _ = app.drain_requests();

        // The picker also covers the message pane.
        app.update(
            Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(app.picker.is_open());
        let _ = app.drain_requests();
        app.update(
            Msg::Answer {
                tag: Tag::MessagesNewest { key: key.clone() },
                result: Ok(Box::new(Response::Messages {
                    conversation: key.clone(),
                    messages: vec![Message::plain("m2", "Ada", "newer", 2, false)],
                    last_read: None,
                    older: false,
                    newer: false,
                })),
            },
            now,
        );
        let asks = app.drain_requests();
        assert!(
            asks.iter().all(|ask| !matches!(ask.tag, Tag::MarkRead { .. })),
            "MarkRead must wait while the picker covers the message pane"
        );
        app.update(
            Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.tag,
            Tag::MarkRead { message_id, .. } if message_id == "m2"
        )));
    }

    #[test]
    fn half_typed_composer_text_stays_with_its_conversation_across_jumps_filters_and_navigation() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        app.accounts = vec![account(Network::Discord)];
        let alpha = conversation("Alpha");
        let beta = conversation("Beta");
        let alpha_key = alpha.key.clone();
        let beta_key = beta.key.clone();
        app.inbox.rows = vec![alpha.clone(), beta.clone()];
        app.inbox.loaded = true;
        app.open_conversation(alpha.clone(), now);
        let _ = app.drain_requests();

        // Half-type a message in Alpha.
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Paste("half typed".into()), now);
        assert_eq!(app.composer_draft(&alpha_key).as_deref(), Some("half typed"));

        // The palette opens over the composer and jumps to Beta.
        app.update(
            Msg::Key(key_event(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            now,
        );
        assert!(app.search.open);
        let asks = app.drain_requests();
        let find_tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::Find { .. }))
            .map(|ask| ask.tag.clone())
            .expect("Find asked");
        app.update(
            Msg::Answer {
                tag: find_tag,
                result: Ok(Box::new(Response::Conversations {
                    conversations: vec![alpha.clone(), beta.clone()],
                    total: 2,
                    counts: InboxCounts::default(),
                })),
            },
            now,
        );
        let entries = app.search.entries(&app);
        let index = entries
            .iter()
            .position(|entry| {
                matches!(entry, crate::ui::search::Entry::Conversation(row) if row.key == beta_key)
            })
            .expect("Beta in palette");
        app.search.selected = index;
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.open.as_ref().unwrap().key, beta_key);
        assert_eq!(app.composer_draft(&alpha_key).as_deref(), Some("half typed"));
        assert_eq!(app.composer_draft(&beta_key).as_deref(), Some(""));

        // The draft timer saves it to Alpha, never to Beta.
        app.on_timer(now + Duration::from_secs(1));
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::SetDraft { conversation, text }
                if *conversation == alpha_key && text == "half typed"
        )));
        assert!(asks.iter().all(|ask| !matches!(
            &ask.request,
            Request::SetDraft { conversation, .. } if *conversation == beta_key
        )));

        // A network filter while the draft is parked leaves the draft untouched.
        app.update(
            Msg::Key(key_event(KeyCode::Char('1'), KeyModifiers::ALT)),
            now,
        );
        assert_eq!(app.inbox.network, Some(Network::Discord));
        let _ = app.drain_requests();
        assert_eq!(app.composer_draft(&alpha_key).as_deref(), Some("half typed"));

        // Leaving the conversation and browsing the sidebar keeps it too.
        app.update(
            Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)),
            now,
        );
        assert!(app.open.is_none());
        let _ = app.drain_requests();
        app.update(
            Msg::Key(key_event(KeyCode::Char('s'), KeyModifiers::NONE)),
            now,
        );
        let _ = app.drain_requests();
        assert_eq!(app.composer_draft(&alpha_key).as_deref(), Some("half typed"));

        // Back in Alpha the draft is there and sends to Alpha only.
        app.open_key(alpha_key.clone(), now);
        let _ = app.drain_requests();
        assert_eq!(app.composer_draft(&alpha_key).as_deref(), Some("half typed"));
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.key_context(), KeyContext::Composer);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        let asks = app.drain_requests();
        let sent = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Send {
                    conversation, text, ..
                } => Some((conversation.clone(), text.clone())),
                _ => None,
            })
            .expect("send");
        assert_eq!(sent, (alpha_key, "half typed".to_owned()));
    }


    fn click_msg(col: u16, row: u16) -> Msg {
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn wheel_msg(col: u16, row: u16, down: bool) -> Msg {
        Msg::Mouse(MouseEvent {
            kind: if down {
                MouseEventKind::ScrollDown
            } else {
                MouseEventKind::ScrollUp
            },
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn mouse_app(messages: Vec<Message>) -> (App, Key, Instant) {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        app.accounts = vec![account(Network::Discord)];
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let _ = app.drain_requests();
        app.apply_newest(key.clone(), messages, None, false, false, now);
        let _ = app.drain_requests();
        (app, key, now)
    }

    fn no_send_delete_or_direct(asks: &[Ask]) -> bool {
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
    fn mouse_click_filters_a_network_and_clicking_the_active_one_clears_it() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Slack), account(Network::Discord)];
        let panes = ui::panes(app.width, app.height);
        let numbered = app.numbered_networks();
        let index = numbered
            .iter()
            .position(|(network, _)| *network == Network::Discord)
            .unwrap();
        let col = panes.networks.x + 2;
        let row = panes.networks.y + 1 + index as u16;
        let _ = app.drain_requests();
        app.update(click_msg(col, row), now);
        assert_eq!(app.inbox.network, Some(Network::Discord));
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox { network: Some(Network::Discord), .. }
        )));
        assert!(no_send_delete_or_direct(&asks));
        // Clicking the active network again shows all networks.
        app.update(click_msg(col, row), now);
        assert_eq!(app.inbox.network, None);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox { network: None, .. }
        )));
        assert!(no_send_delete_or_direct(&asks));
    }

    #[test]
    fn mouse_click_opens_an_inbox_row_and_keeps_the_other_draft_parked() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        app.accounts = vec![account(Network::Discord)];
        let alpha = conversation("Alpha");
        let beta = conversation("Beta");
        let alpha_key = alpha.key.clone();
        let beta_key = beta.key.clone();
        app.inbox.rows = vec![alpha.clone(), beta.clone()];
        app.inbox.loaded = true;
        app.open_conversation(alpha.clone(), now);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Paste("half typed".into()), now);
        let panes = ui::panes(app.width, app.height);
        let inner = ui::inner(panes.conversations);
        let _ = app.drain_requests();
        // Row 1 is Beta.
        app.update(click_msg(inner.x + 2, inner.y + 1), now);
        assert_eq!(app.open.as_ref().unwrap().key, beta_key);
        assert_eq!(app.composer_draft(&alpha_key).as_deref(), Some("half typed"));
        assert!(!app.composer.focused);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: Page::Newest, .. } if *conversation == beta_key
        )));
        assert!(no_send_delete_or_direct(&asks));
    }

    #[test]
    fn mouse_click_in_the_composer_only_focuses_it() {
        let now = Instant::now();
        let (mut app, key, _) = mouse_app(vec![Message::plain("m1", "Ada", "hello", 1, false)]);
        let panes = ui::panes(app.width, app.height);
        let col = panes.composer.x + 2;
        let row = panes.composer.y + 2;
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Paste("draft".into()), now);
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(!app.composer.is_focused_for(&key));
        let _ = app.drain_requests();
        app.update(click_msg(col, row), now);
        assert_eq!(app.key_context(), KeyContext::Composer);
        assert!(app.composer.is_focused_for(&key));
        assert_eq!(app.composer_draft(&key).as_deref(), Some("draft"));
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));
    }

    fn app_layout(app: &App) -> messages::MessageLayout {
        let panes = ui::panes_for(app);
        let inner = ui::inner(panes.messages);
        let pane = app.open.as_ref().unwrap();
        let opts = messages::LayoutOptions {
            show_spoilers: app.show_spoilers,
            media: Some(&app.media),
            account: Some(pane.key.account()),
        };
        messages::layout_with(&pane.messages, usize::from(inner.width), unix_now(), &opts)
    }

    #[test]
    fn mouse_click_selects_a_message_reveals_a_spoiler_and_toggles_a_reaction() {
        let now = Instant::now();
        let mut secret = Message::plain("m2", "Ada", "before secret after", 2, false);
        secret.spans = vec![protocol::Span {
            start: 7,
            end: 13,
            style: protocol::Style::Spoiler,
        }];
        let mut reacted = Message::plain("m3", "Ada", "nice", 3, false);
        reacted.reactions = vec![protocol::Reaction {
            emoji: "👍".into(),
            count: 1,
            mine: false,
            ..protocol::Reaction::default()
        }];
        let (mut app, key, _) = mouse_app(vec![
            Message::plain("m1", "Ada", "hello", 1, false),
            secret,
            reacted,
        ]);
        let panes = ui::panes(app.width, app.height);
        let inner = ui::inner(panes.messages);
        let laid = app_layout(&app);
        let _ = app.drain_requests();

        // Click a line of m1 selects it.
        let line = laid
            .line_messages
            .iter()
            .position(|index| index.is_some_and(|i| app.open.as_ref().unwrap().messages[i].id == "m1"))
            .unwrap();
        app.update(click_msg(inner.x + 1, inner.y + line as u16), now);
        assert_eq!(app.picker.selected_message_id(&key), Some("m1"));
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));

        // Click the hidden spoiler reveals it; it does not send or delete.
        let spoiler_line = laid
            .line_messages
            .iter()
            .position(|index| index.is_some_and(|i| app.open.as_ref().unwrap().messages[i].id == "m2"))
            .and_then(|_| {
                (0..laid.lines.len()).find(|line| {
                    (0..usize::from(inner.width))
                        .any(|col| crate::text::hidden_spoiler_at(&laid.lines[*line], col))
                })
            })
            .expect("hidden spoiler line");
        let spoiler_col = (0..usize::from(inner.width))
            .find(|col| crate::text::hidden_spoiler_at(&laid.lines[spoiler_line], *col))
            .unwrap();
        assert!(!app.show_spoilers);
        app.update(
            click_msg(inner.x + spoiler_col as u16, inner.y + spoiler_line as u16),
            now,
        );
        assert!(app.show_spoilers);
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));

        // Click the reaction chip toggles mine on: React, no Send/Delete.
        let laid = app_layout(&app);
        let chip_line = laid
            .line_reactions
            .iter()
            .position(|chips| !chips.is_empty())
            .expect("reaction line");
        let chip = &laid.line_reactions[chip_line][0];
        app.update(
            click_msg(inner.x + chip.start as u16, inner.y + chip_line as u16),
            now,
        );
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::React { message_id, emoji, on: true, .. }
                if message_id == "m3" && emoji == "👍"
        )));
        assert!(no_send_delete_or_direct(&asks));
    }

    #[test]
    fn mouse_wheel_scrolls_messages_pages_back_and_keeps_focus_and_draft() {
        let now = Instant::now();
        let messages: Vec<Message> = (0..40)
            .map(|i| Message::plain(format!("m{i}"), "Ada", format!("line {i}"), i, false))
            .collect();
        let (mut app, key, _) = mouse_app(messages);
        app.open.as_mut().unwrap().older = true;
        app.open.as_mut().unwrap().offset_from_bottom = 0;
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Paste("still typing".into()), now);
        let panes = ui::panes(app.width, app.height);
        let col = panes.messages.x + 3;
        let row = panes.messages.y + 3;
        let _ = app.drain_requests();
        app.update(wheel_msg(col, row, false), now);
        assert!(app.open.as_ref().unwrap().offset_from_bottom > 0);
        assert!(app.composer.is_focused_for(&key));
        assert_eq!(app.composer_draft(&key).as_deref(), Some("still typing"));
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));

        // Keep wheeling up until the top pages back older messages as the keys do.
        let mut older_asked = false;
        for _ in 0..200 {
            app.update(wheel_msg(col, row, false), now);
            let asks = app.drain_requests();
            assert!(no_send_delete_or_direct(&asks));
            if asks.iter().any(|ask| matches!(
                &ask.request,
                Request::Messages { conversation, page: Page::Before { .. }, .. }
                    if *conversation == key
            )) {
                older_asked = true;
                break;
            }
        }
        assert!(older_asked, "wheel up pages back older messages");
        assert!(app.composer.is_focused_for(&key));
        assert_eq!(app.composer_draft(&key).as_deref(), Some("still typing"));
        let before = app.open.as_ref().unwrap().offset_from_bottom;
        app.update(wheel_msg(col, row, true), now);
        assert!(app.open.as_ref().unwrap().offset_from_bottom < before);
        assert!(app.composer.is_focused_for(&key));
        assert_eq!(app.composer_draft(&key).as_deref(), Some("still typing"));
    }

    #[test]
    fn mouse_wheel_over_the_inbox_scrolls_rows_without_moving_focus_or_losing_the_draft() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        app.accounts = vec![account(Network::Discord)];
        let rows: Vec<Conversation> = (0..8)
            .map(|i| conversation(&format!("Chat {i}")))
            .collect();
        let alpha = rows[0].clone();
        let alpha_key = alpha.key.clone();
        app.inbox.rows = rows;
        app.inbox.loaded = true;
        app.open_conversation(alpha.clone(), now);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Paste("draft stays".into()), now);
        let panes = ui::panes(app.width, app.height);
        let inner = ui::inner(panes.conversations);
        let _ = app.drain_requests();
        assert_eq!(app.inbox.selected, 0);
        app.update(wheel_msg(inner.x + 2, inner.y + 2, true), now);
        assert_eq!(app.inbox.selected, 3);
        assert_eq!(app.open.as_ref().unwrap().key, alpha_key);
        assert_eq!(app.key_context(), KeyContext::Composer);
        assert!(app.composer.is_focused_for(&alpha_key));
        assert_eq!(app.composer_draft(&alpha_key).as_deref(), Some("draft stays"));
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));
    }

    #[test]
    fn mouse_movement_and_release_do_nothing_and_never_redraw() {
        let (mut app, key, now) = mouse_app(vec![Message::plain("m1", "Ada", "hello", 1, false)]);
        app.notice = Some("still here".into());
        let panes = ui::panes(app.width, app.height);
        let col = panes.messages.x + 2;
        let row = panes.messages.y + 2;
        let _ = app.drain_requests();
        for kind in [
            MouseEventKind::Moved,
            MouseEventKind::Drag(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
            MouseEventKind::Down(MouseButton::Right),
        ] {
            let dirty = app.update(
                Msg::Mouse(MouseEvent {
                    kind,
                    column: col,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
                now,
            );
            assert!(!dirty, "{kind:?} must not ask for a redraw");
        }
        assert_eq!(app.notice.as_deref(), Some("still here"));
        assert_eq!(app.composer_draft(&key).as_deref(), Some(""));
        assert!(app.drain_requests().is_empty());
        assert!(app.picker.selected_message_id(&app.open.as_ref().unwrap().key).is_none());
    }


    fn drag_msg(col: u16, row: u16) -> Msg {
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn up_msg(col: u16, row: u16) -> Msg {
        Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn column_app(width: u16, height: u16) -> (App, Key, Instant) {
        let now = Instant::now();
        let mut app = App::new(width, height);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        app.accounts = vec![account(Network::Discord)];
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let _ = app.drain_requests();
        app.open.as_mut().unwrap().messages =
            vec![Message::plain("m1", "Ada", "hello there", 1, false)];
        app.open.as_mut().unwrap().loaded = true;
        app.open.as_mut().unwrap().loading_newest = false;
        app.open.as_mut().unwrap().last_read = None;
        let _ = app.drain_requests();
        (app, key, now)
    }

    #[test]
    fn dragging_the_column_borders_resizes_with_minimums_and_never_clicks_underneath() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        app.accounts = vec![account(Network::Discord)];
        app.inbox.rows = vec![conversation("Alpha"), conversation("Beta")];
        app.inbox.loaded = true;
        let _ = app.drain_requests();
        let panes = ui::panes_for(&app);
        assert_eq!(
            (panes.networks.width, panes.conversations.width, panes.messages.width),
            (14, 32, 54)
        );
        let row = 4;
        let first = panes.networks.right() - 1;
        // Pressing the border starts a drag and clicks nothing behind it.
        assert!(!app.update(click_msg(first, row), now));
        assert!(app.open.is_none());
        assert_eq!(app.inbox.selected, 0);
        assert!(app.drain_requests().is_empty());
        // Dragging right widens Networks, taking width from the message pane.
        assert!(app.update(drag_msg(first + 6, row), now));
        let resized = ui::panes_for(&app);
        assert_eq!(
            (resized.networks.width, resized.conversations.width, resized.messages.width),
            (20, 32, 48)
        );
        assert!(app.open.is_none());
        assert_eq!(app.inbox.selected, 0);
        assert!(app.drain_requests().is_empty());
        // Dragging past the minimum message width clamps; further movement does not redraw.
        assert!(app.update(drag_msg(500, row), now));
        let maxed = ui::panes_for(&app);
        assert_eq!(maxed.messages.width, crate::columns::MESSAGES_MIN);
        assert_eq!(
            maxed.networks.width,
            100 - crate::columns::CONVERSATIONS_MIN - crate::columns::MESSAGES_MIN
        );
        assert!(!app.update(drag_msg(501, row), now), "no width change, no redraw");
        assert!(!app.update(up_msg(501, row), now));
        let saved = app.take_save_columns().expect("saved when the drag ends");
        assert_eq!(saved.networks, maxed.networks.width);
        assert!(app.take_save_columns().is_none());

        // The second border resizes the conversation list and the message pane.
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        let panes = ui::panes_for(&app);
        let second = panes.conversations.right() - 1;
        assert!(!app.update(click_msg(second, row), now));
        assert!(app.update(drag_msg(second - 10, row), now));
        let resized = ui::panes_for(&app);
        assert_eq!(
            (resized.networks.width, resized.conversations.width, resized.messages.width),
            (14, 22, 64)
        );
        // Dragging past the conversation minimum clamps the list and keeps it usable.
        assert!(app.update(drag_msg(0, row), now));
        let minned = ui::panes_for(&app);
        assert_eq!(minned.conversations.width, crate::columns::CONVERSATIONS_MIN);
        assert!(minned.networks.width >= crate::columns::NETWORKS_MIN);
        assert!(minned.messages.width >= crate::columns::MESSAGES_MIN);
        assert_eq!(
            minned.networks.width + minned.conversations.width + minned.messages.width,
            100
        );
        assert!(!app.update(drag_msg(0, row), now), "clamped width did not change");
        app.update(up_msg(0, row), now);
        assert_eq!(
            app.take_save_columns().map(|cols| cols.conversations),
            Some(crate::columns::CONVERSATIONS_MIN)
        );

        // Movement without a held button during a drag does nothing and does not save.
        let mut app = App::new(100, 30);
        app.columns = crate::columns::Columns::new(24, 20);
        let panes = ui::panes_for(&app);
        let border = panes.networks.right() - 1;
        assert!(!app.update(click_msg(border, row), now));
        let moved = Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: border + 5,
            row,
            modifiers: KeyModifiers::NONE,
        });
        assert!(!app.update(moved, now), "hover never redraws, even during a drag");
        assert_eq!(app.columns, crate::columns::Columns::new(24, 20));
        assert!(app.take_save_columns().is_none());
    }

    #[test]
    fn double_click_on_a_border_resets_the_default_widths_and_saves() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.columns = crate::columns::Columns::new(24, 20);
        let panes = ui::panes_for(&app);
        let border = panes.networks.right() - 1;
        let row = 3;
        assert!(!app.update(click_msg(border, row), now));
        let dirty = app.update(click_msg(border, row), now + Duration::from_millis(120));
        assert!(dirty, "resetting to defaults changes the drawn widths");
        assert_eq!(app.columns, crate::columns::Columns::default());
        assert_eq!(app.take_save_columns(), Some(crate::columns::Columns::default()));
        // No drag is left running after the reset.
        assert!(!app.update(drag_msg(border + 8, row), now + Duration::from_millis(130)));
        assert_eq!(app.columns, crate::columns::Columns::default());
    }

    #[test]
    fn shrinking_the_terminal_clamps_for_drawing_without_overwriting_the_saved_widths() {
        let now = Instant::now();
        let (mut app, _key, _) = column_app(120, 30);
        app.columns = crate::columns::Columns::new(30, 50);
        let wide = ui::panes_for(&app);
        assert_eq!(
            (wide.networks.width, wide.conversations.width, wide.messages.width),
            (30, 50, 40)
        );
        app.update(Msg::Resize(60, 30), now);
        let narrow = ui::panes_for(&app);
        assert_eq!(
            (narrow.networks.width, narrow.conversations.width, narrow.messages.width),
            (28, 12, 20)
        );
        assert_eq!(app.columns, crate::columns::Columns::new(30, 50));
        // Drawing at the narrow width does not touch the stored preference.
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 30)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        assert_eq!(app.columns, crate::columns::Columns::new(30, 50));
        // Growing the terminal restores the saved preference.
        app.update(Msg::Resize(120, 30), now);
        let restored = ui::panes_for(&app);
        assert_eq!(
            (restored.networks.width, restored.conversations.width, restored.messages.width),
            (30, 50, 40)
        );
    }

    #[test]
    fn wrapping_images_clicks_and_mark_read_visibility_follow_the_resized_columns() {
        let now = Instant::now();
        let (mut app, key, _) = column_app(100, 30);
        let long = "word ".repeat(30);
        let mut file = protocol::MediaFile::new("p1", protocol::MediaKind::Image);
        file.width = 800;
        file.height = 600;
        let mut message = Message::plain("m2", "Ada", &long, 2, false);
        message.attachments = vec![protocol::Attachment::new("sunset.jpg", file)];
        app.open.as_mut().unwrap().messages.push(message);
        app.open.as_mut().unwrap().loaded = true;
        let wide_lines = app_layout(&app).lines.len();
        let wide_cols = app_layout(&app).boxes[0].cols;
        // Make the conversation list wide enough that the message pane is at its minimum.
        app.columns = crate::columns::Columns::new(14, 66);
        let panes = ui::panes_for(&app);
        assert_eq!(panes.messages.width, crate::columns::MESSAGES_MIN);
        let narrow_lines = app_layout(&app).lines.len();
        let narrow_cols = app_layout(&app).boxes[0].cols;
        assert!(narrow_lines > wide_lines, "narrower message pane wraps into more lines");
        assert!(narrow_cols < wide_cols, "image boxes shrink with the message pane");
        assert!(narrow_cols <= ui::inner(panes.messages).width);

        // Add older filler messages so scrolling to the top can hide the newest m2.
        let filler: Vec<Message> = (0..20)
            .map(|i| Message::plain(format!("old{i}"), "Ada", "hi", i, false))
            .collect();
        let mut all = vec![app.open.as_ref().unwrap().messages[0].clone()];
        all.extend(filler);
        all.push(app.open.as_ref().unwrap().messages[1].clone());
        app.open.as_mut().unwrap().messages = all;

        // A click in the message pane hits the line layout at the new width and selects m2.
        let laid = app_layout(&app);
        let inner = ui::inner(panes.messages);
        let line = laid
            .line_messages
            .iter()
            .rposition(|index| index.is_some_and(|i| app.open.as_ref().unwrap().messages[i].id == "m2"))
            .unwrap();
        let total = laid.lines.len();
        let height = usize::from(inner.height);
        let start = total.saturating_sub(height);
        if line >= start && line < total {
            app.update(click_msg(inner.x + 1, inner.y + (line - start) as u16), now);
            assert_eq!(app.picker.selected_message_id(&key), Some("m2"));
        }

        // MarkRead uses the resized message pane: scrolling so m2 is off screen sends none.
        let _ = key;
        let _ = app.drain_requests();
        app.read.in_flight = None;
        app.read.last_sent.clear();
        app.open.as_mut().unwrap().offset_from_bottom = total;
        let _ = app.drain_requests();
        app.maybe_mark_read(now);
        assert!(app.drain_requests().iter().all(|ask| !matches!(
            &ask.tag,
            Tag::MarkRead { message_id, .. } if message_id == "m2"
        )));
        app.read.in_flight = None;
        app.read.last_sent.clear();
        // Back at the bottom m2 is visible and MarkRead follows.
        app.open.as_mut().unwrap().offset_from_bottom = 0;
        app.maybe_mark_read(now);
        assert!(app
            .drain_requests()
            .iter()
            .any(|ask| matches!(&ask.tag, Tag::MarkRead { message_id, .. } if message_id == "m2")));
    }


    fn ids(app: &App) -> Vec<String> {
        app.open
            .as_ref()
            .map(|open| open.messages.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn newest_page_replaces_the_pending_row_with_the_confirmed_message() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let mut pending = Message::plain("client-42", "Me", "hello", 10, true);
        pending.state = protocol::SendState::Pending;
        pending.client_id = Some("client-42".into());
        app.apply_newest(key.clone(), vec![pending], None, false, false, now);
        assert_eq!(ids(&app), vec!["client-42"]);
        let mut confirmed = Message::plain("net-99", "Me", "hello", 10, true);
        confirmed.client_id = Some("client-42".into());
        app.apply_newest(key.clone(), vec![confirmed], None, false, false, now);
        assert_eq!(ids(&app), vec!["net-99"], "the confirmed row replaces its pending one");
    }

    #[test]
    fn fetched_pages_are_authoritative_within_their_covered_range() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let m = |id: &str, text: &str, sent: i64| Message::plain(id, "Ada", text, sent, false);
        // m2 is deleted/expired in chatd: a newest page that covers m1..m3 no longer has it.
        app.apply_newest(
            key.clone(),
            vec![m("m1", "one", 1), m("m2", "two", 2), m("m3", "three", 3)],
            None,
            false,
            false,
            now,
        );
        app.apply_newest(
            key.clone(),
            vec![m("m1", "one", 1), m("m3", "three edited", 3)],
            None,
            false,
            false,
            now,
        );
        assert_eq!(ids(&app), vec!["m1", "m3"], "a held message inside the page is gone");
        assert_eq!(app.open.as_ref().unwrap().messages[1].text, "three edited");
    }

    #[test]
    fn an_older_page_replaces_held_messages_and_keeps_what_it_does_not_cover() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let m = |id: &str, text: &str, sent: i64| Message::plain(id, "Ada", text, sent, false);
        app.apply_newest(
            key.clone(),
            vec![m("m1", "stale", 1), m("m2", "two", 2), m("m3", "three", 3)],
            None,
            true,
            false,
            now,
        );
        app.on_answer(
            Tag::MessagesOlder {
                key: key.clone(),
                anchor: "m3".into(),
            },
            Ok(Response::Messages {
                conversation: key.clone(),
                messages: vec![m("m0", "older", 0), m("m2b", "replacement", 2)],
                last_read: None,
                older: false,
                newer: false,
            }),
            now,
        );
        assert_eq!(ids(&app), vec!["m0", "m2b", "m3"], "the Before page covers m0..m3 exclusive");
    }


    #[test]
    fn a_settled_message_remaps_the_selection_and_reply_target_from_its_pending_id() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let mut pending = Message::plain("client-42", "Me", "", 10, true);
        pending.state = protocol::SendState::Pending;
        pending.client_id = Some("client-42".into());
        app.apply_newest(key.clone(), vec![pending], None, false, false, now);
        app.picker.select_message(&key, "client-42".into());
        // Reply to the selected pending row, then the confirmed message arrives.
        app.update(
            Msg::Key(key_event(KeyCode::Char('R'), KeyModifiers::NONE)),
            now,
        );
        app.update(Msg::Paste("reply text".into()), now);
        let mut confirmed = Message::plain("net-99", "Me", "", 10, true);
        confirmed.client_id = Some("client-42".into());
        app.apply_newest(key.clone(), vec![confirmed], None, false, false, now);
        assert_eq!(ids(&app), vec!["net-99"]);
        assert_eq!(app.picker.selected_message_id(&key), Some("net-99"));
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Send { conversation, text, reply_to, .. }
                if *conversation == key && text == "reply text" && reply_to.as_deref() == Some("net-99")
        )));
    }

    #[test]
    fn around_pages_are_authoritative_within_their_range_and_empty_answers_change_nothing() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let m = |id: &str, text: &str, sent: i64| Message::plain(id, "Ada", text, sent, false);
        app.apply_newest(
            key.clone(),
            vec![m("m1", "one", 1), m("m2", "stale", 2), m("m3", "three", 3)],
            None,
            false,
            false,
            now,
        );
        // Jumping around m1: the answer spans m1..m3, so stale m2 in between is gone.
        assert!(crate::ui::search::on_around(
            &mut app,
            key.clone(),
            "m1".into(),
            vec![m("m1", "one", 1), m("m3", "three edited", 3)],
            None,
            false,
            true,
        ));
        assert_eq!(ids(&app), vec!["m1", "m3"]);
        assert_eq!(app.open.as_ref().unwrap().messages[1].text, "three edited");
        // An empty Around answer does not wipe what is held.
        assert!(!crate::ui::search::on_around(
            &mut app,
            key.clone(),
            "m1".into(),
            Vec::new(),
            None,
            false,
            false,
        ));
        assert_eq!(ids(&app), vec!["m1", "m3"]);
    }

    #[test]
    fn newest_refresh_keeps_older_paged_back_messages_and_scroll_anchor() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let row = conversation("General");
        let key = row.key.clone();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let page: Vec<Message> = (0..30)
            .map(|i| Message::plain(format!("m{i}"), "Ada", format!("line {i}"), i, false))
            .collect();
        app.apply_newest(key.clone(), page.clone(), None, true, false, now);
        let older = vec![Message::plain("old", "Ada", "paged back", -1, false)];
        // Paging back returns `old` before the oldest held message m0.
        app.on_answer(
            Tag::MessagesOlder {
                key: key.clone(),
                anchor: "m0".into(),
            },
            Ok(Response::Messages {
                conversation: key.clone(),
                messages: older.clone(),
                last_read: None,
                older: false,
                newer: false,
            }),
            now,
        );
        assert_eq!(
            app.open.as_ref().unwrap().messages.first().map(|m| m.id.as_str()),
            Some("old")
        );
        let before_ids = ids(&app);
        let old_total = app_layout(&app).lines.len();
        let height = app.message_dims().map_or(1, |(_, h)| h);
        app.open.as_mut().unwrap().offset_from_bottom = 3.min(old_total.saturating_sub(height)).max(1);
        let before_offset = app.open.as_ref().unwrap().offset_from_bottom;
        let mut newest = page.clone();
        newest.push(Message::plain("m30", "Ada", "newest", 30, false));
        app.apply_newest(key.clone(), newest, None, false, false, now);
        let after_ids = ids(&app);
        assert_eq!(after_ids.first().map(String::as_str), Some("old"), "paged-back older message stays");
        assert_eq!(&after_ids[1..], &before_ids[1..].iter().cloned().chain([ "m30".to_owned() ]).collect::<Vec<_>>()[..]);
        let new_total = app_layout(&app).lines.len();
        assert!(new_total > old_total);
        assert_eq!(app.open.as_ref().unwrap().offset_from_bottom, before_offset + (new_total - old_total));
    }

}
