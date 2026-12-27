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
use crate::open;
use crate::ui;
use crate::ui::composer::Composer;
use crate::ui::messages;
use crate::ui::search;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use protocol::{
    AccountKey, BrowsedChannel, CatalogKind, Capabilities, Change, Conversation, ConversationKind, ErrorCode,
    InboxCounts, InboxFilter, Key, Keychain, MediaFile, Message, Network, NetworkStatus, Page, Request,
    Response, SendState, ThreadSummary, Typist, Watching, AccountStatus, PAGE_LIMIT,
};
use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A change to what is on screen is sent once it has been still this long.
pub const WATCH_QUIET: Duration = Duration::from_millis(200);
/// However long changes keep coming, chatd hears within this.
pub const WATCH_LATEST: Duration = Duration::from_secs(1);
/// chatd lapses the TUI's watch entry after 90 s without Watch or Wait. Waits refresh it normally;
/// this re-sends an unchanged watch so an entry lost to sleep or a chatd restart comes back.
pub const WATCH_REFRESH: Duration = Duration::from_secs(45);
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
    StartThread { parent: Key, root_id: String },
    PreviewChannel { key: Key },
    Join { conversation: Key },
    ChannelAction {
        kind: crate::channel::ActionKind,
        conversation: Key,
    },
    BrowseChannels {
        space: Key,
        epoch: u64,
        append: bool,
    },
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
    Attach(crate::attach::Event),
    Mouse(MouseEvent),
}

/// One request the app wants sent to chatd.
#[derive(Debug)]
pub struct Ask {
    pub tag: Tag,
    pub request: Request,
}

#[derive(Debug)]
pub struct InboxState {
    pub rows: Vec<Conversation>,
    /// How many server rows are in `rows` (ghost rows kept after being read do not count).
    pub page_len: usize,
    pub total: u32,
    pub counts: InboxCounts,
    pub filter: InboxFilter,
    pub apps_open: bool,
    pub apps_all: bool,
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

impl Default for InboxState {
    fn default() -> Self {
        InboxState {
            rows: Vec::new(),
            page_len: 0,
            total: 0,
            counts: InboxCounts::default(),
            filter: InboxFilter::All,
            apps_open: false,
            apps_all: false,
            selected: 0,
            scroll: 0,
            loaded: false,
            loading: false,
            loading_more: false,
            network: None,
            epoch: 0,
        }
    }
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
    /// The root message shown above a thread's replies, and never one of `messages`.
    pub root: Option<Message>,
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

/// Which of the two reading panes has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Conversation,
    Thread,
}

#[derive(Debug)]
pub struct ThreadPane {
    /// The conversation the root message belongs to.
    pub parent: Key,
    /// The thread's own conversation, with `root` set and `messages` holding its replies.
    pub pane: OpenConversation,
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
    sent_at: Option<Instant>,
}

impl WatchState {
    fn forget(&mut self) {
        self.sent = None;
        self.changed_at = None;
        self.due = None;
        self.sent_at = None;
    }
}

/// An in-progress drag of a column divider.
#[derive(Debug, Clone, Copy)]
struct ColumnDrag {
    divider: ui::Divider,
    start_col: u16,
    start_conversations: u16,
    start_thread: u16,
    moved: bool,
}

#[derive(Debug, Clone)]
struct PendingOpen {
    target: open::FileTarget,
}

fn default_launcher() -> Box<dyn open::Launcher> {
    #[cfg(test)]
    {
        Box::new(open::NullLauncher)
    }
    #[cfg(not(test))]
    {
        Box::new(open::SystemLauncher)
    }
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
    pub thread: Option<ThreadPane>,
    pub focus_pane: FocusPane,
    pub composer: Composer,
    pub search: search::Palette,
    /// A one-line message from a refusal or a failed request, cleared on the next keypress.
    pub notice: Option<String>,
    /// A short non-error status line, such as a file being fetched or opened.
    pub status_note: Option<String>,
    /// Reactions, message selection and the emoji, sticker and GIF picker.
    pub picker: ui::picker::PickerState,
    pub quit: bool,
    pub media: MediaState,
    pub show_spoilers: bool,
    /// Networks are drawn as logos from a Nerd Font rather than as shapes.
    pub nerd_icons: bool,
    pub open_chooser: Option<open::Chooser>,
    pub browse: ui::browse::Browser,
    pub help: ui::help::HelpState,
    pub leave_confirm: Option<crate::channel::LeaveConfirm>,
    pub(crate) attach_prompt: ui::attach::Prompt,
    pub(crate) attach_jobs: Vec<crate::attach::Job>,
    pub(crate) attach_worker: Option<std::sync::mpsc::Sender<crate::attach::Job>>,
    pub(crate) attach_seq: u64,
    launcher: Box<dyn open::Launcher>,
    open_dir: std::path::PathBuf,
    pending_open: HashMap<(AccountKey, String), PendingOpen>,
    restart_client: bool,
    outbox: Vec<Ask>,
    watch: WatchState,
    read: ReadState,
    started: u64,
    /// This shell's id in `Watch` and `Wait`, so chatd keeps its entry apart from the desktop's.
    pub(crate) client: String,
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
            thread: None,
            focus_pane: FocusPane::Conversation,
            composer: Composer::new(),
            search: search::Palette::default(),
            notice: None,
            status_note: None,
            picker: ui::picker::PickerState::default(),
            quit: false,
            media: MediaState::default(),
            show_spoilers: false,
            nerd_icons: false,
            open_chooser: None,
            browse: ui::browse::Browser::default(),
            help: ui::help::HelpState::default(),
            leave_confirm: None,
            attach_prompt: ui::attach::Prompt::default(),
            attach_jobs: Vec::new(),
            attach_worker: None,
            attach_seq: 0,
            launcher: default_launcher(),
            open_dir: protocol::support_dir().join("tui-open"),
            pending_open: HashMap::new(),
            restart_client: false,
            outbox: Vec::new(),
            watch: WatchState::default(),
            read: ReadState::default(),
            started: 0,
            client: crate::client::id(),
        }
    }

    /// Builds the app with column widths loaded from the support directory.
    pub fn new_with_columns(width: u16, height: u16, columns: crate::columns::Columns) -> App {
        let mut app = App::new(width, height);
        app.columns = columns;
        app
    }

    #[cfg(test)]
    pub(crate) fn set_launcher(&mut self, launcher: Box<dyn open::Launcher>) {
        self.launcher = launcher;
    }

    #[cfg(test)]
    pub(crate) fn set_open_dir(&mut self, dir: std::path::PathBuf) {
        self.open_dir = dir;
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

    /// The pane whose keys, selection and composer are active. A thread that replaces the
    /// conversation in a narrow terminal keeps the focus even if the conversation had it.
    pub fn effective_focus_pane(&self) -> FocusPane {
        if self.thread.is_some() && ui::panes_for(self).thread_replaces {
            FocusPane::Thread
        } else {
            self.focus_pane
        }
    }

    pub fn active_pane(&self) -> Option<&OpenConversation> {
        match self.effective_focus_pane() {
            FocusPane::Thread => self.thread.as_ref().map(|thread| &thread.pane),
            FocusPane::Conversation => self.open.as_ref(),
        }
        .or_else(|| self.open.as_ref())
    }

    pub fn active_key(&self) -> Option<Key> {
        self.active_pane().map(|pane| pane.key.clone())
    }

    pub(crate) fn pane_for_key(&self, key: &Key) -> Option<&OpenConversation> {
        if self.open.as_ref().is_some_and(|pane| pane.key == *key) {
            return self.open.as_ref();
        }
        self.thread
            .as_ref()
            .filter(|thread| thread.pane.key == *key)
            .map(|thread| &thread.pane)
    }

    pub(crate) fn pane_for_key_mut(&mut self, key: &Key) -> Option<&mut OpenConversation> {
        if self.open.as_ref().is_some_and(|pane| pane.key == *key) {
            return self.open.as_mut();
        }
        if self
            .thread
            .as_ref()
            .is_some_and(|thread| thread.pane.key == *key)
        {
            return self.thread.as_mut().map(|thread| &mut thread.pane);
        }
        None
    }

    /// Switches which pane owns the keyboard and parks the composer with that pane.
    fn set_focus_pane(&mut self, pane: FocusPane, now: Instant) -> bool {
        if pane == FocusPane::Thread && self.thread.is_none() {
            return false;
        }
        let pane = if pane == FocusPane::Conversation
            && self.thread.is_some()
            && ui::panes_for(self).thread_replaces
        {
            FocusPane::Thread
        } else {
            pane
        };
        if self.focus_pane == pane {
            return false;
        }
        self.focus_pane = pane;
        if let Some(key) = self.active_key() {
            if self.composer.active_key() != Some(&key) {
                self.composer.open(key);
            }
        }
        self.mark_watch_dirty(now);
        true
    }

    pub fn key_context(&self) -> KeyContext {
        if self.picker.is_open() {
            KeyContext::Picker
        } else if let Some(pane) = self.active_pane() {
            if self.composer.is_focused_for(&pane.key) {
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

    /// Networks shown in the network bar, in pane order, numbered from 1.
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
        let moved = self.nav_follow_network(network, now);
        if self.inbox.network == network {
            return moved;
        }
        self.inbox.network = network;
        self.reset_inbox_page();
        self.inbox.total = 0;
        self.inbox.counts = InboxCounts::default();
        self.load_inbox_first();
        self.mark_watch_dirty(now);
        true
    }

    fn reset_inbox_page(&mut self) {
        self.inbox.rows.clear();
        self.inbox.page_len = 0;
        self.inbox.selected = 0;
        self.inbox.scroll = 0;
        self.inbox.loaded = false;
        self.inbox.loading = false;
        self.inbox.loading_more = false;
    }

    pub(crate) fn toggle_inbox_filter(&mut self, now: Instant) -> bool {
        let next = match self.inbox.filter {
            InboxFilter::Unread => InboxFilter::All,
            _ => InboxFilter::Unread,
        };
        self.set_inbox_kind(next, now)
    }

    pub(crate) fn set_inbox_kind(&mut self, filter: InboxFilter, now: Instant) -> bool {
        if self.inbox.filter == filter || !matches!(filter, InboxFilter::All | InboxFilter::Unread) {
            return false;
        }
        self.inbox.filter = filter;
        self.reset_inbox_page();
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
            usize::from(ui::sidebar::list_area(panes.conversations).height)
        }
    }

    fn message_dims_for_pane(&self, pane: FocusPane) -> Option<(usize, usize)> {
        let panes = ui::panes_for(self);
        if panes.too_small {
            return None;
        }
        let rect = match pane {
            FocusPane::Conversation => {
                if self.thread.is_some() && panes.thread_replaces {
                    return None;
                }
                panes.messages
            }
            FocusPane::Thread => {
                if self.thread.is_none() {
                    return None;
                }
                panes.thread_messages
            }
        };
        let inner = ui::inner(rect);
        (inner.width > 0 && inner.height > 0)
            .then_some((usize::from(inner.width), usize::from(inner.height)))
    }

    fn message_dims(&self) -> Option<(usize, usize)> {
        self.message_dims_for_pane(FocusPane::Conversation)
    }

    fn active_message_dims(&self) -> Option<(usize, usize)> {
        self.message_dims_for_pane(self.effective_focus_pane())
            .or_else(|| self.message_dims())
    }

    fn pane_target_by_key(&self, key: &Key) -> Option<FocusPane> {
        if self.open.as_ref().is_some_and(|pane| pane.key == *key) {
            Some(FocusPane::Conversation)
        } else if self
            .thread
            .as_ref()
            .is_some_and(|thread| thread.pane.key == *key)
        {
            Some(FocusPane::Thread)
        } else {
            None
        }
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
        let readable = !self.picker.is_open()
            && !self.search.open
            && self.open_chooser.is_none()
            && !self.browse.open
            && !self.help.open
            && self.leave_confirm.is_none()
            && !self.attach_prompt.open;
        let focused = self.focus == FocusState::Focused && readable;
        Watching {
            conversation: self.active_key(),
            people: Vec::new(),
            members: None,
            space: crate::ui::sidebar::watched_space(self),
            rows,
            focused,
            active: self.is_active(now) && readable,
            client: self.client.clone(),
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
        self.watch.sent_at = Some(now);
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
        if let Some(at) = self.watch.sent_at {
            consider(at + WATCH_REFRESH);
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
        if self.watch.sent_at.is_some_and(|at| now.saturating_duration_since(at) >= WATCH_REFRESH) {
            self.watch.sent = None;
            self.watch.due = Some(now);
        }
        if self.watch.due.is_some_and(|due| due <= now) {
            self.send_watch(now);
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
        let covered_before = self.picker.is_open()
            || self.search.open
            || self.open_chooser.is_some()
            || self.browse.open
            || self.help.open
            || self.leave_confirm.is_some()
            || self.attach_prompt.open;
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
            Msg::Attach(event) => self.handle_attach_event(event, now),
            Msg::Mouse(mouse) => self.on_mouse(mouse, now),
            Msg::Media(event) => self.media.on_event(event),
            Msg::Answer { tag, result } => match result {
                Ok(response) => self.on_answer(tag, Ok(*response), now),
                Err(err) => self.on_answer(tag, Err(err), now),
            },
        };
        if covered_before
            != (self.picker.is_open()
                || self.search.open
                || self.open_chooser.is_some()
                || self.browse.open
                || self.help.open
                || self.leave_confirm.is_some()
                || self.attach_prompt.open)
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
            if self.status_note.take().is_some() {
                dirty = true;
            }
            self.touch_input(now);
            if self.composer.has_confirm() && self.on_confirm_key(key) {
                return true;
            }
        }
        if self.attach_prompt.open {
            return self.attach_prompt_key(key, now) || dirty;
        }
        if self.leave_confirm.is_some() {
            let _ = crate::channel::on_confirm_key(self, key, now);
            return true;
        }
        if self.help.open {
            return ui::help::handle_key(self, key, now) || dirty;
        }
        if self.browse.open {
            return ui::browse::handle_key(self, key, now) || dirty;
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
        if self.open_chooser.is_some() {
            return self.on_open_chooser_key(key, now) || dirty;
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
                if self.thread.is_some() {
                    self.close_thread(now) || dirty
                } else if self.open.take().is_some() {
                    self.focus_pane = FocusPane::Conversation;
                    self.composer.leave();
                    let _ = self.read.in_flight.take();
                    self.mark_watch_dirty(now);
                    true
                } else if self.nav.is_inbox() && self.inbox.apps_open {
                    self.close_apps(now) || dirty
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
            KeyAction::ToggleInboxFilter => {
                if self.nav.is_inbox() {
                    self.toggle_inbox_filter(now) || dirty
                } else {
                    dirty
                }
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
                    let last = self.inbox_len().saturating_sub(1);
                    self.select_inbox_to(last, now)
                } else {
                    self.nav_select_last(now)
                };
                changed || dirty
            }
            KeyAction::OpenSelected => {
                if !self.nav.is_inbox() {
                    self.nav_open_selected(now) || dirty
                } else {
                    self.activate_inbox_index(self.inbox.selected, now) || dirty
                }
            }
            KeyAction::ToggleCollapse => self.nav_toggle_collapsed(now) || dirty,
            KeyAction::GoInbox => self.nav_go_inbox(now) || dirty,
            KeyAction::BrowseHome => self.nav_browse_home(now) || dirty,
            KeyAction::BrowseFolders => self.nav_browse_folders(now) || dirty,
            KeyAction::BrowseSpaces => self.nav_browse_spaces(now) || dirty,
            KeyAction::BrowseThreads => self.nav_browse_threads(now) || dirty,
            KeyAction::ScrollUp(step) => {
                let lines = ui::step_lines(step, self.active_message_dims().map_or(1, |(_, h)| h));
                self.scroll_messages_up(lines, now) || dirty
            }
            KeyAction::ScrollDown(step) => {
                let lines = ui::step_lines(step, self.active_message_dims().map_or(1, |(_, h)| h));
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
            KeyAction::OpenThread => self.open_thread_for_selected(now) || dirty,
            KeyAction::OpenLinkOrFile => self.open_selected_message_target(now) || dirty,
            KeyAction::BrowseChannels => ui::browse::open(self, now) || dirty,
            KeyAction::JoinChannel => self.ask_join_channel(now) || dirty,
            KeyAction::ChannelMute => crate::channel::perform(self, crate::channel::ActionKind::Mute, now) || dirty,
            KeyAction::ChannelStar => crate::channel::perform(self, crate::channel::ActionKind::Star, now) || dirty,
            KeyAction::ChannelMarkRead => crate::channel::perform(self, crate::channel::ActionKind::MarkRead, now) || dirty,
            KeyAction::ChannelLeave => crate::channel::perform(self, crate::channel::ActionKind::Leave, now) || dirty,
            KeyAction::AttachFile => self.open_attach_prompt(false, now) || dirty,
            KeyAction::Help => {
                ui::help::open(self);
                self.mark_watch_dirty(now);
                true
            }
            KeyAction::SwitchPane => {
                if self.thread.is_some() {
                    let next = match self.effective_focus_pane() {
                        FocusPane::Conversation => FocusPane::Thread,
                        FocusPane::Thread => FocusPane::Conversation,
                    };
                    let switched = self.set_focus_pane(next, now);
                    if switched {
                        self.focus_composer(now);
                    }
                    switched || dirty
                } else {
                    dirty
                }
            }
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
            return before.conversations.width != after.conversations.width
                || before.messages.width != after.messages.width
                || before.thread.width != after.thread.width
                || before.thread_replaces != after.thread_replaces;
        }
        self.last_border_click = Some((divider, now));
        let panes = ui::panes_for(self);
        self.drag = Some(ColumnDrag {
            divider,
            start_col: col,
            start_conversations: panes.conversations.width,
            start_thread: panes.thread.width,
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
            ui::Divider::Conversations => drag.start_conversations,
            ui::Divider::Thread => drag.start_thread,
        };
        let target = match drag.divider {
            ui::Divider::Thread => (i32::from(start) - delta).clamp(0, i32::from(u16::MAX)) as u16,
            _ => (i32::from(start) + delta).clamp(0, i32::from(u16::MAX)) as u16,
        };
        let mut next = self.columns;
        match drag.divider {
            ui::Divider::Conversations => next.conversations = target,
            ui::Divider::Thread => next.thread = target,
        }
        let widths = crate::columns::widths(self.width, next);
        match drag.divider {
            ui::Divider::Conversations => next.conversations = widths.0,
            ui::Divider::Thread => {
                let (_, thread_w, _) = crate::columns::thread_split(widths.1, next);
                next.thread = thread_w;
            }
        }
        let before = ui::panes_for(self);
        let after = ui::panes_with_thread(self.width, self.height, next, self.thread.is_some());
        let changed = before.conversations.width != after.conversations.width
            || before.messages.width != after.messages.width
            || before.thread.width != after.thread.width
            || before.thread_replaces != after.thread_replaces;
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
        let mut dirty = self.notice.take().is_some() || self.status_note.take().is_some();
        self.touch_input(now);
        if self.help.open || self.leave_confirm.is_some() || self.attach_prompt.open {
            return dirty;
        }
        if self.browse.open {
            return ui::browse::mouse_click(self, col, row, now) || dirty;
        }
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
        if self.open_chooser.is_some() {
            let chosen = self.open_chooser.as_ref().and_then(|chooser| {
                ui::open::item_at(chooser, self.width, self.height, col, row)
                    .and_then(|index| chooser.items.get(index).cloned())
            });
            if let Some(item) = chosen {
                self.open_chooser = None;
                return self.activate_open_item(item, true, now) || dirty;
            }
            return dirty;
        }
        let panes = ui::panes_for(self);
        if panes.too_small {
            return dirty;
        }
        if let Some(divider) = ui::divider_at(&panes, col, row) {
            return self.border_press(divider, col, now) || dirty;
        }
        if point_in(panes.bar, col, row) {
            if let Some(hit) = ui::sidebar::bar_at(self, panes.bar, col, row) {
                let target = match hit {
                    ui::sidebar::FilterTarget::All => None,
                    ui::sidebar::FilterTarget::Network(network) => Some(network),
                };
                return self.set_inbox_filter(target, now) || dirty;
            }
            return dirty;
        }
        if point_in(panes.conversations, col, row) {
            if ui::sidebar::view_link_at(panes.conversations, col, row) {
                let changed = if self.nav.is_inbox() {
                    self.nav_browse_home(now)
                } else {
                    self.nav_go_inbox(now)
                };
                return changed || dirty;
            }
            if self.nav.is_inbox() {
                if let Some(target) =
                    ui::sidebar::inbox_filter_at(self, panes.conversations, col, row)
                {
                    let done = match target {
                        ui::sidebar::InboxFilterTarget::All => {
                            self.set_inbox_kind(InboxFilter::All, now)
                        }
                        ui::sidebar::InboxFilterTarget::Unread => {
                            self.set_inbox_kind(InboxFilter::Unread, now)
                        }
                    };
                    return done || dirty;
                }
                if let Some(index) =
                    ui::sidebar::inbox_row_at(self, panes.conversations, col, row)
                {
                    let moved = self.select_inbox_to(index, now);
                    let activated = self.activate_inbox_index(self.inbox.selected, now);
                    return moved || activated || dirty;
                }
            } else if let Some(index) =
                ui::sidebar::nav_row_at(self, panes.conversations, col, row)
            {
                let changed = self.nav_click_row(index, now);
                return changed || dirty;
            }
            return dirty;
        }
        if !panes.thread_replaces && point_in(panes.messages, col, row) {
            self.set_focus_pane(FocusPane::Conversation, now);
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
                Some(ui::messages::MessageClick::Thread(message_id)) => {
                    let root = self.open.as_ref().and_then(|open| {
                        open.messages
                            .iter()
                            .find(|message| message.id == message_id)
                            .cloned()
                    });
                    return self.open_thread_for_message(root, now) || dirty;
                }
                Some(ui::messages::MessageClick::Open { message_id, item }) => {
                    let Some(open) = &self.open else { return dirty };
                    let key = open.key.clone();
                    let changed = self.picker.select_message(&key, message_id);
                    return self.activate_open_item(item, false, now) || changed || dirty;
                }
                Some(ui::messages::MessageClick::Refused { message_id, words }) => {
                    if let Some(open) = &self.open {
                        let key = open.key.clone();
                        self.picker.select_message(&key, message_id);
                    }
                    self.notice = Some(words);
                    return true;
                }
                None => return dirty,
            }
        }
        if point_in(panes.thread_messages, col, row) && self.thread.is_some() {
            self.set_focus_pane(FocusPane::Thread, now);
            let Some(thread) = &self.thread else {
                return dirty;
            };
            let key = thread.pane.key.clone();
            match ui::messages::click_target_pane(self, &thread.pane, panes.thread_messages, col, row) {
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
                    let changed = self.picker.select_message(&key, message_id);
                    return changed || dirty;
                }
                Some(ui::messages::MessageClick::Open { message_id, item }) => {
                    let changed = self.picker.select_message(&key, message_id);
                    return self.activate_open_item(item, false, now) || changed || dirty;
                }
                Some(ui::messages::MessageClick::Refused { message_id, words }) => {
                    self.picker.select_message(&key, message_id);
                    self.notice = Some(words);
                    return true;
                }
                Some(ui::messages::MessageClick::Thread(_)) | None => return dirty,
            }
        }
        if !panes.thread_replaces && point_in(panes.composer, col, row) {
            if self.open.is_some() && !self.composer.has_confirm() {
                self.set_focus_pane(FocusPane::Conversation, now);
                return self.focus_composer(now) || dirty;
            }
            return dirty;
        }
        if self.thread.is_some() && point_in(panes.thread_composer, col, row) {
            if !self.composer.has_confirm() {
                self.set_focus_pane(FocusPane::Thread, now);
                return self.focus_composer(now) || dirty;
            }
            return dirty;
        }
        dirty
    }

    fn on_mouse_wheel(&mut self, col: u16, row: u16, delta: isize, now: Instant) -> bool {
        const WHEEL_LINES: usize = 3;
        const WHEEL_ROWS: isize = 3;
        let mut dirty = self.notice.take().is_some() || self.status_note.take().is_some();
        self.touch_input(now);
        if self.help.open {
            return ui::help::scroll(self, delta * 3) || dirty;
        }
        if self.leave_confirm.is_some() || self.attach_prompt.open {
            return dirty;
        }
        if self.browse.open {
            return ui::browse::mouse_wheel(self, col, row, delta) || dirty;
        }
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
        if self.open_chooser.is_some() {
            return dirty;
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
        if point_in(panes.thread_messages, col, row) && self.thread.is_some() {
            let changed = if delta < 0 {
                self.scroll_pane_up(FocusPane::Thread, WHEEL_LINES, now)
            } else {
                self.scroll_pane_down(FocusPane::Thread, WHEEL_LINES, now)
            };
            return changed || dirty;
        }
        if !panes.thread_replaces && point_in(panes.messages, col, row) {
            let changed = if delta < 0 {
                self.scroll_pane_up(FocusPane::Conversation, WHEEL_LINES, now)
            } else {
                self.scroll_pane_down(FocusPane::Conversation, WHEEL_LINES, now)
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
        if self.thread.is_some() && ui::panes_for(self).thread_replaces {
            self.focus_pane = FocusPane::Thread;
            if let Some(key) = self.active_key() {
                if self.composer.active_key() != Some(&key) {
                    self.composer.open(key);
                }
            }
        }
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
                    || self
                        .thread
                        .as_ref()
                        .is_some_and(|thread| thread.pane.key == conversation)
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
                for target in [FocusPane::Conversation, FocusPane::Thread] {
                    if let Some(pane) = self.pane_for_target_mut(target) {
                        if pane.key == conversation {
                            changed = true;
                            if pane.loading_newest {
                                pane.refresh_newest = true;
                            } else {
                                pane.loading_newest = true;
                                request = true;
                            }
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
            Change::Upload {
                conversation,
                client_id,
                sent,
                total,
            } => self.composer_upload_progress(&conversation, &client_id, sent, total),
            Change::Media { account, file } => {
                let changed = self.media.observe(&account, &file);
                let settled = self.settle_pending_open(&account, &file);
                changed || settled
            }
            Change::Typing {
                conversation,
                typists,
            } => {
                let mut changed = false;
                for target in [FocusPane::Conversation, FocusPane::Thread] {
                    if let Some(pane) = self.pane_for_target_mut(target) {
                        if pane.key == conversation {
                            let active = active_typists(typists.clone(), now);
                            if pane.typists != active {
                                pane.typists = active;
                                changed = true;
                            }
                        }
                    }
                }
                changed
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
        let mut request_keys = Vec::new();
        for target in [FocusPane::Conversation, FocusPane::Thread] {
            if let Some(pane) = self.pane_for_target_mut(target) {
                pane.loading_older = false;
                pane.loading_newest = true;
                pane.refresh_newest = false;
                request_keys.push(pane.key.clone());
            }
        }
        for key in request_keys {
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
                filter: self.inbox.filter,
                offset: 0,
                limit: PAGE_LIMIT,
            },
        );
    }

    fn maybe_load_inbox_more(&mut self) {
        if self.inbox.loading_more || !self.inbox.loaded {
            return;
        }
        if self.inbox.page_len >= usize::try_from(self.inbox.total).unwrap_or(usize::MAX) {
            return;
        }
        if self.inbox.selected + 3 < self.inbox_len() {
            return;
        }
        self.inbox.loading_more = true;
        let offset = self.inbox.page_len as u32;
        let epoch = self.inbox.epoch;
        self.ask(
            Tag::Inbox {
                offset,
                append: true,
                epoch,
            },
            Request::Inbox {
                network: self.inbox.network,
                filter: self.inbox.filter,
                offset,
                limit: PAGE_LIMIT,
            },
        );
    }

    fn inbox_len(&self) -> usize {
        ui::sidebar::inbox_row_count(self)
    }

    fn clamp_inbox_scroll(&mut self) {
        let len = self.inbox_len();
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
        let len = self.inbox_len();
        if len == 0 {
            return false;
        }
        let current = self.inbox.selected.min(len - 1);
        let next = if delta >= 0 {
            current.saturating_add(delta as usize).min(len - 1)
        } else {
            current.saturating_sub(delta.unsigned_abs())
        };
        self.select_inbox_to(next, now)
    }

    pub(crate) fn select_inbox_to(&mut self, index: usize, now: Instant) -> bool {
        let len = self.inbox_len();
        if len == 0 {
            return false;
        }
        let index = index.min(len - 1);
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

    /// Opens the selected Inbox display row: a conversation, the Apps fold, or Show n more.
    pub(crate) fn activate_inbox_index(&mut self, index: usize, now: Instant) -> bool {
        let Some(row) = ui::sidebar::inbox_rows(self).get(index).cloned() else {
            return false;
        };
        match row {
            ui::sidebar::InboxRow::Conversation(row) | ui::sidebar::InboxRow::App(row) => {
                self.open_conversation(row, now);
                true
            }
            ui::sidebar::InboxRow::Apps(apps) => {
                self.inbox.apps_open = !apps.open;
                if !self.inbox.apps_open {
                    self.inbox.apps_all = false;
                }
                let anchor = ui::sidebar::InboxAnchor::Apps;
                if let Some(index) = ui::sidebar::inbox_anchor_index(self, &anchor) {
                    self.inbox.selected = index;
                }
                let _ = self.clamp_inbox_scroll();
                true
            }
            ui::sidebar::InboxRow::AppsMore(_) => {
                self.inbox.apps_all = true;
                let anchor = ui::sidebar::InboxAnchor::Apps;
                if let Some(index) = ui::sidebar::inbox_anchor_index(self, &anchor) {
                    self.inbox.selected = index;
                }
                let _ = self.clamp_inbox_scroll();
                true
            }
        }
    }

    fn close_apps(&mut self, now: Instant) -> bool {
        if !self.inbox.apps_open {
            return false;
        }
        self.inbox.apps_open = false;
        self.inbox.apps_all = false;
        let anchor = ui::sidebar::InboxAnchor::Apps;
        if let Some(index) = ui::sidebar::inbox_anchor_index(self, &anchor) {
            self.inbox.selected = index;
        }
        let _ = self.clamp_inbox_scroll();
        self.mark_watch_dirty(now);
        true
    }

    pub(crate) fn open_conversation(&mut self, row: Conversation, now: Instant) {
        let key = row.key.clone();
        self.thread = None;
        self.focus_pane = FocusPane::Conversation;
        self.composer.open(key.clone());
        self.picker.clear_selection();
        self.open = Some(OpenConversation {
            key: key.clone(),
            row,
            root: None,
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
            Some(row) => self.open_with_preview(row, now),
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

    fn open_with_preview(&mut self, row: Conversation, now: Instant) {
        if !row.joined
            && row.kind != ConversationKind::Thread
            && self.account_capabilities(&row.key).browse_channels
        {
            self.open_preview(row, now);
        } else {
            self.open_conversation(row, now);
        }
    }

    /// Opens an unjoined public channel through `PreviewChannel` for a read-only view, then
    /// asks for its messages once chatd has stored the preview row.
    fn open_preview(&mut self, row: Conversation, now: Instant) {
        let key = row.key.clone();
        self.thread = None;
        self.focus_pane = FocusPane::Conversation;
        self.composer.open(key.clone());
        self.picker.clear_selection();
        self.open = Some(OpenConversation {
            key: key.clone(),
            row,
            root: None,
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
            Tag::PreviewChannel { key: key.clone() },
            Request::PreviewChannel { conversation: key },
        );
    }

    /// Opens one channel chosen in the channel browser: joined channels open directly; unjoined
    /// ones open a read-only preview where the account can browse channels.
    pub(crate) fn open_browsed_channel(&mut self, channel: BrowsedChannel, now: Instant) {
        let known = self
            .inbox
            .rows
            .iter()
            .find(|row| row.key == channel.key)
            .cloned()
            .or_else(|| {
                self.nav
                    .conversations
                    .iter()
                    .find(|row| row.key == channel.key)
                    .cloned()
            })
            .or_else(|| {
                self.open
                    .as_ref()
                    .filter(|pane| pane.key == channel.key)
                    .map(|pane| pane.row.clone())
            });
        let mut unknown = false;
        let mut row = match known {
            Some(row) => row,
            None => {
                unknown = true;
                let title = if channel.name.trim().is_empty() {
                    channel.key.id.clone()
                } else {
                    channel.name.clone()
                };
                Conversation::new(channel.key.clone(), ConversationKind::Channel, title)
            }
        };
        row.joined = channel.joined;
        if !channel.joined {
            row.read_only = true;
        } else if unknown {
            row.read_only = channel.archived;
        }
        if !channel.topic.is_empty() {
            row.topic = channel.topic.clone();
        }
        row.private = channel.private;
        row.archived = channel.archived;
        if !channel.joined && self.account_capabilities(&row.key).browse_channels {
            self.open_preview(row, now);
        } else {
            self.open_conversation(row, now);
            if unknown && channel.joined {
                self.ask(
                    Tag::Row {
                        key: channel.key.clone(),
                    },
                    Request::Conversation {
                        conversation: channel.key,
                    },
                );
            }
        }
    }

    fn close_thread(&mut self, now: Instant) -> bool {
        if self.thread.take().is_some() {
            self.focus_pane = FocusPane::Conversation;
            let _ = self.read.in_flight.take();
            if let Some(open) = &self.open {
                self.composer.open(open.key.clone());
            }
            self.notice = None;
            self.mark_watch_dirty(now);
            true
        } else {
            false
        }
    }

    pub(crate) fn account_capabilities(&self, key: &Key) -> Capabilities {
        self.accounts
            .iter()
            .find(|account| account.key == key.account())
            .map(|account| account.can)
            .unwrap_or_default()
    }

    /// Opens the thread of the selected message when there is one, or starts one where the
    /// desktop client allows it.
    fn open_thread_for_selected(&mut self, now: Instant) -> bool {
        if self.effective_focus_pane() == FocusPane::Thread && self.thread.is_some() {
            self.notice = Some("A thread does not open inside a thread.".to_owned());
            return true;
        }
        let message = self.selected_message().cloned();
        self.open_thread_for_message(message, now)
    }

    fn open_thread_for_message(&mut self, message: Option<Message>, now: Instant) -> bool {
        let Some(open) = &self.open else {
            return false;
        };
        if !open.row.joined {
            self.notice = Some("Preview only — join this channel before opening threads.".to_owned());
            return true;
        }
        let parent_key = open.key.clone();
        let parent_kind = open.row.kind;
        let Some(message) = message else {
            self.notice = Some("Select a message to open its thread.".to_owned());
            return true;
        };
        if message.state == SendState::Sent {
            if let Some(thread) = message.thread.as_ref() {
                let id = thread.id.clone();
                self.open_thread_pane(message, id, now);
                return true;
            }
        }
        let caps = self.account_capabilities(&parent_key);
        if starts_thread(&message, &caps, parent_kind) {
            if parent_key.network == Network::Discord {
                let root_id = message.id.clone();
                self.notice = None;
                self.ask(
                    Tag::StartThread {
                        parent: parent_key.clone(),
                        root_id: root_id.clone(),
                    },
                    Request::StartThread {
                        conversation: parent_key,
                        message: Some(root_id),
                        name: String::new(),
                        private: false,
                        auto_archive_minutes: None,
                        first_message: String::new(),
                    },
                );
                return true;
            }
            if let Some(key) = derived_thread_key(&parent_key, parent_kind, &message) {
                self.open_thread_pane(message, key.id, now);
                return true;
            }
        }
        self.notice = Some("This message can't start a thread.".to_owned());
        true
    }

    fn open_thread_pane(&mut self, mut root: Message, thread_id: String, now: Instant) {
        let Some(open) = &self.open else {
            return;
        };
        let parent_key = open.key.clone();
        let mut row = open.row.clone();
        let thread_key = Key {
            id: thread_id,
            ..parent_key.clone()
        };
        if root.thread.is_none() {
            let summary = ThreadSummary {
                id: thread_key.id.clone(),
                replies: 0,
                last: 0,
                participants: Vec::new(),
                unread: 0,
            };
            root.thread = Some(summary.clone());
            if let Some(open) = &mut self.open {
                if let Some(message) = open
                    .messages
                    .iter_mut()
                    .find(|message| message.id == root.id && message.thread.is_none())
                {
                    message.thread = Some(summary);
                }
            }
        }
        row.key = thread_key.clone();
        row.kind = ConversationKind::Thread;
        let pane = OpenConversation {
            key: thread_key.clone(),
            row,
            root: Some(root),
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
        };
        self.thread = Some(ThreadPane {
            parent: parent_key,
            pane,
        });
        self.focus_pane = FocusPane::Thread;
        self.composer.open(thread_key.clone());
        self.notice = None;
        self.mark_watch_dirty(now);
        self.ask(
            Tag::MessagesNewest {
                key: thread_key.clone(),
            },
            Request::Messages {
                conversation: thread_key.clone(),
                page: Page::Newest,
                limit: PAGE_LIMIT,
            },
        );
        self.ask(
            Tag::Reactions {
                conversation: thread_key.clone(),
            },
            Request::Reactions {
                conversation: thread_key,
            },
        );
    }

    fn pane_line_count(&self, pane: &OpenConversation, width: usize) -> usize {
        let opts = messages::LayoutOptions {
            show_spoilers: self.show_spoilers,
            media: Some(&self.media),
            account: Some(pane.key.account()),
        };
        messages::line_count_with(pane, width, unix_now(), &opts)
    }

    fn pane_for_target(&self, target: FocusPane) -> Option<&OpenConversation> {
        match target {
            FocusPane::Conversation => self.open.as_ref(),
            FocusPane::Thread => self.thread.as_ref().map(|thread| &thread.pane),
        }
    }

    fn pane_for_target_mut(&mut self, target: FocusPane) -> Option<&mut OpenConversation> {
        match target {
            FocusPane::Conversation => self.open.as_mut(),
            FocusPane::Thread => self.thread.as_mut().map(|thread| &mut thread.pane),
        }
    }

    fn max_offset_for(&self, target: FocusPane) -> usize {
        let Some((width, height)) = self.message_dims_for_pane(target) else {
            return 0;
        };
        self.pane_for_target(target)
            .map_or(0, |pane| self.pane_line_count(pane, width))
            .saturating_sub(height)
    }

    fn clamp_open_scroll(&mut self) {
        for target in [FocusPane::Conversation, FocusPane::Thread] {
            let max_offset = self.max_offset_for(target);
            if let Some(pane) = self.pane_for_target_mut(target) {
                pane.offset_from_bottom = pane.offset_from_bottom.min(max_offset);
            }
        }
    }

    fn scroll_pane_up(&mut self, target: FocusPane, lines: usize, now: Instant) -> bool {
        let max_offset = self.max_offset_for(target);
        let Some(pane) = self.pane_for_target_mut(target) else {
            return false;
        };
        let before = pane.offset_from_bottom;
        pane.offset_from_bottom = pane
            .offset_from_bottom
            .saturating_add(lines)
            .min(max_offset);
        let key = pane.key.clone();
        let changed = pane.offset_from_bottom != before;
        self.maybe_load_older_for_key(&key);
        self.maybe_mark_read(now);
        changed
    }

    fn scroll_pane_down(&mut self, target: FocusPane, lines: usize, now: Instant) -> bool {
        let Some(pane) = self.pane_for_target_mut(target) else {
            return false;
        };
        let before = pane.offset_from_bottom;
        pane.offset_from_bottom = pane.offset_from_bottom.saturating_sub(lines);
        let changed = pane.offset_from_bottom != before;
        self.maybe_mark_read(now);
        changed
    }

    fn scroll_pane_top(&mut self, target: FocusPane, now: Instant) -> bool {
        let max_offset = self.max_offset_for(target);
        let Some(pane) = self.pane_for_target_mut(target) else {
            return false;
        };
        let changed = pane.offset_from_bottom != max_offset;
        pane.offset_from_bottom = max_offset;
        let key = pane.key.clone();
        self.maybe_load_older_for_key(&key);
        self.maybe_mark_read(now);
        changed
    }

    fn scroll_pane_bottom(&mut self, target: FocusPane, now: Instant) -> bool {
        let Some(pane) = self.pane_for_target_mut(target) else {
            return false;
        };
        let changed = pane.offset_from_bottom != 0;
        pane.offset_from_bottom = 0;
        self.maybe_mark_read(now);
        changed
    }

    fn scroll_messages_up(&mut self, lines: usize, now: Instant) -> bool {
        self.scroll_pane_up(self.effective_focus_pane(), lines, now)
    }

    fn scroll_messages_down(&mut self, lines: usize, now: Instant) -> bool {
        self.scroll_pane_down(self.effective_focus_pane(), lines, now)
    }

    fn scroll_messages_top(&mut self, now: Instant) -> bool {
        self.scroll_pane_top(self.effective_focus_pane(), now)
    }

    fn scroll_messages_bottom(&mut self, now: Instant) -> bool {
        self.scroll_pane_bottom(self.effective_focus_pane(), now)
    }

    fn maybe_load_older(&mut self) {
        if let Some(key) = self.active_key() {
            self.maybe_load_older_for_key(&key);
        }
    }

    fn maybe_load_older_for_key(&mut self, key: &Key) {
        let Some(target) = self.pane_target_by_key(key) else {
            return;
        };
        let Some((width, height)) = self.message_dims_for_pane(target) else {
            return;
        };
        let show_spoilers = self.show_spoilers;
        let media = &self.media;
        let pane = match target {
            FocusPane::Conversation => self.open.as_mut(),
            FocusPane::Thread => self.thread.as_mut().map(|thread| &mut thread.pane),
        };
        let Some(pane) = pane else {
            return;
        };
        if !pane.loaded || !pane.older || pane.loading_older || pane.messages.is_empty() {
            return;
        }
        let opts = messages::LayoutOptions {
            show_spoilers,
            media: Some(media),
            account: Some(pane.key.account()),
        };
        let total = messages::line_count_with(pane, width, unix_now(), &opts);
        let max_offset = total.saturating_sub(height);
        if pane.offset_from_bottom < max_offset.saturating_sub(2) {
            return;
        }
        let root_id = pane.root.as_ref().map(|root| root.id.as_str());
        let Some(first) = pane
            .messages
            .iter()
            .find(|message| Some(message.id.as_str()) != root_id)
        else {
            return;
        };
        pane.loading_older = true;
        let key = pane.key.clone();
        let id = first.id.clone();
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

    fn maybe_mark_read(&mut self, _now: Instant) {
        if self.focus != FocusState::Focused || self.read.in_flight.is_some() {
            return;
        }
        // The palette and the picker cover the message panes, so what is "on screen" is not
        // readable and must not be marked read.
        if self.picker.is_open()
            || self.search.open
            || self.open_chooser.is_some()
            || self.browse.open
            || self.help.open
            || self.leave_confirm.is_some()
            || self.attach_prompt.open
        {
            return;
        }
        let target = self.effective_focus_pane();
        let Some((width, height)) = self.message_dims_for_pane(target) else {
            return;
        };
        let Some(pane) = self.pane_for_target(target) else {
            return;
        };
        if !pane.loaded || !pane.row.joined {
            return;
        }
        let opts = messages::LayoutOptions {
            show_spoilers: self.show_spoilers,
            media: Some(&self.media),
            account: Some(pane.key.account()),
        };
        let Some(newest) = messages::visible_newest_pane_with(
            pane,
            width,
            height,
            pane.offset_from_bottom,
            unix_now(),
            &opts,
        ) else {
            return;
        };
        if newest.state != SendState::Sent || newest.deleted {
            return;
        }
        if pane.root.as_ref().is_some_and(|root| root.id == newest.id) {
            return;
        }
        let key = pane.key.clone();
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
        let Some(account) = self.open.as_ref().map(|pane| pane.key.account()) else {
            return;
        };
        let now = unix_now();
        let font = self.media.font();
        let mut wants = Vec::new();
        for (target, pane) in [
            (FocusPane::Conversation, self.open.as_ref()),
            (
                FocusPane::Thread,
                self.thread.as_ref().map(|thread| &thread.pane),
            ),
        ] {
            let Some(pane) = pane else {
                continue;
            };
            if !pane.loaded {
                continue;
            }
            let Some((width, height)) = self.message_dims_for_pane(target) else {
                continue;
            };
            let laid = {
                let opts = messages::LayoutOptions {
                    show_spoilers: self.show_spoilers,
                    media: Some(&self.media),
                    account: Some(pane.key.account()),
                };
                messages::layout_pane_with(pane, width, now, &opts)
            };
            let total = laid.lines.len();
            let offset = pane.offset_from_bottom.min(total.saturating_sub(height));
            let end = total.saturating_sub(offset);
            let start = end.saturating_sub(height);
            wants.extend(messages::visible_wants(&laid, start, end, font));
        }
        if self.picker.is_open() {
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
                let mut changed = false;
                for target in [FocusPane::Conversation, FocusPane::Thread] {
                    if let Some(pane) = self.pane_for_target_mut(target) {
                        if Some(&pane.key) == conversation.as_ref() {
                            let active = active_typists(typists.clone(), now);
                            if pane.typists != active {
                                pane.typists = active;
                                changed = true;
                            }
                        }
                    }
                }
                changed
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
            (
                Tag::ChannelAction {
                    kind: crate::channel::ActionKind::Leave,
                    conversation,
                },
                Ok(Response::Ok),
            ) => {
                if self.open.as_ref().is_some_and(|pane| pane.key == conversation)
                    || self
                        .thread
                        .as_ref()
                        .is_some_and(|thread| thread.pane.key == conversation)
                {
                    self.thread = None;
                    self.open = None;
                    self.focus_pane = FocusPane::Conversation;
                    self.composer.leave();
                    let _ = self.read.in_flight.take();
                    self.mark_watch_dirty(now);
                    true
                } else {
                    false
                }
            }
            (Tag::ChannelAction { .. }, Ok(Response::Ok)) => false,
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
            (Tag::Typing { .. }, Ok(Response::Ok)) => {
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
            (Tag::Fetch { account, ids }, Ok(Response::Media { files })) => {
                let mut changed = false;
                for file in &files {
                    changed |= self.media.observe(&account, file);
                    changed |= self.settle_pending_open(&account, file);
                }
                for id in &ids {
                    if !files.iter().any(|file| file.id == *id) {
                        if let Some(pending) =
                            self.pending_open.remove(&(account.clone(), id.clone()))
                        {
                            self.status_note = None;
                            self.notice = Some(format!(
                                "Couldn't fetch {}: The download could not start.",
                                pending.target.name
                            ));
                            changed = true;
                        }
                    }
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
                Tag::StartThread { parent, root_id },
                Ok(Response::Conversation { conversation }),
            ) => self.apply_thread_started(parent, root_id, conversation, now),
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
            (
                Tag::PreviewChannel { key },
                Ok(Response::Conversation { conversation }),
            ) => {
                let mut changed = self.apply_row(key.clone(), conversation, now);
                if self.open.as_ref().is_some_and(|pane| pane.key == key) {
                    if let Some(pane) = self.open.as_mut() {
                        pane.loading_newest = true;
                        pane.loaded = false;
                    }
                    self.ask(
                        Tag::MessagesNewest { key: key.clone() },
                        Request::Messages {
                            conversation: key.clone(),
                            page: Page::Newest,
                            limit: PAGE_LIMIT,
                        },
                    );
                    self.ask(
                        Tag::Reactions {
                            conversation: key.clone(),
                        },
                        Request::Reactions { conversation: key },
                    );
                    changed = true;
                }
                changed
            }
            (Tag::Join { conversation }, Ok(Response::Conversation { conversation: answered })) => {
                let title = answered.title.clone();
                let mut changed = self.apply_row(conversation.clone(), answered, now);
                if self.open.as_ref().is_some_and(|pane| pane.key == conversation) {
                    changed = true;
                }
                self.status_note = Some(format!("Joined {title}"));
                changed
            }
            (Tag::Join { conversation }, Ok(Response::Ok)) => {
                if let Some(pane) = self.open.as_mut().filter(|pane| pane.key == conversation) {
                    pane.row.joined = true;
                    pane.row.read_only = false;
                    true
                } else {
                    false
                }
            }
            (
                Tag::BrowseChannels {
                    space,
                    epoch,
                    append,
                },
                Ok(Response::BrowsedChannels { channels, cursor }),
            ) => ui::browse::on_page(self, &space, epoch, append, channels, cursor),
            (tag, Ok(Response::Error { code, detail })) => {
                let words = error_words(action_of(&tag), code, &detail);
                if let Tag::React { conversation, .. } = &tag {
                    self.picker.forget_rules(conversation);
                }
                self.fail_tag(&tag, true);
                let words = if let Tag::Fetch { account, ids } = &tag {
                    self.pending_fetch_failed(account, ids, &words).unwrap_or(words)
                } else {
                    words
                };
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
        let pending_words = if let Tag::Fetch { account, ids } = &tag {
            self.pending_fetch_failed(account, ids, &words)
        } else {
            None
        };
        self.fail_tag(&tag, gone);
        if gone || silent {
            return false;
        }
        self.notice = Some(pending_words.unwrap_or(words));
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
                if let Some(pane) = self.pane_for_key_mut(key) {
                    pane.loading_newest = false;
                    pane.refresh_newest = false;
                }
            }
            Tag::MessagesOlder { key, .. } => {
                if let Some(pane) = self.pane_for_key_mut(key) {
                    pane.loading_older = false;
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
            Tag::Discard { .. } | Tag::Typing { .. } | Tag::Delete { .. } => {}
            Tag::React { .. } | Tag::Reactions { .. } | Tag::Catalog { .. } => {}
            Tag::ComposerEmoji { .. } => {}
            Tag::Find { .. }
            | Tag::People { .. }
            | Tag::Search { .. }
            | Tag::StartDirect { .. }
            | Tag::MessagesAround { .. } => search::on_failed(self, tag),
            Tag::StartThread { .. } => {}
            Tag::PreviewChannel { key } => {
                if let Some(pane) = self.pane_for_key_mut(key) {
                    pane.loading_newest = false;
                    pane.refresh_newest = false;
                }
            }
            Tag::Join { .. } | Tag::ChannelAction { .. } => {}
            Tag::BrowseChannels {
                space,
                epoch,
                append,
            } => ui::browse::on_failed(self, space, *epoch, *append),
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
            self.inbox.page_len += conversations.len();
            for row in conversations {
                if !self.inbox.rows.iter().any(|known| known.key == row.key) {
                    self.inbox.rows.push(row);
                }
            }
        } else {
            self.inbox.loading = false;
            self.inbox.loaded = true;
            let fresh_len = conversations.len();
            let selected = ui::sidebar::inbox_anchor_at(self, self.inbox.selected);
            if self.inbox.filter == InboxFilter::Unread {
                // A row read while it is open leaves the fresh page. Keep it in place with
                // its badge cleared so the selection and the open conversation do not jump.
                let old = std::mem::take(&mut self.inbox.rows);
                let fresh_by_key: HashMap<&Key, &Conversation> = conversations
                    .iter()
                    .map(|row| (&row.key, row))
                    .collect();
                let mut kept = Vec::with_capacity(old.len() + conversations.len());
                let mut kept_keys = std::collections::HashSet::new();
                for row in old {
                    if let Some(now) = fresh_by_key.get(&row.key) {
                        if kept_keys.insert(row.key.clone()) {
                            kept.push((*now).clone());
                        }
                    } else {
                        let mut cleared = row;
                        cleared.unread = 0;
                        cleared.mentions = 0;
                        if kept_keys.insert(cleared.key.clone()) {
                            kept.push(cleared);
                        }
                    }
                }
                for row in conversations {
                    if kept_keys.insert(row.key.clone()) {
                        kept.push(row);
                    }
                }
                self.inbox.rows = kept;
            } else {
                self.inbox.rows = conversations;
            }
            self.inbox.page_len = fresh_len;
            self.inbox.selected = selected
                .as_ref()
                .and_then(|anchor| ui::sidebar::inbox_anchor_index(self, anchor))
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
        if let Some(thread) = &mut self.thread {
            if let Some(row) = self
                .inbox
                .rows
                .iter()
                .find(|row| row.key == thread.pane.key)
            {
                thread.pane.row = row.clone();
            }
        }
        self.mark_watch_dirty(now);
        self.maybe_load_inbox_more();
        true
    }

    fn apply_row(&mut self, key: Key, conversation: Conversation, now: Instant) -> bool {
        let mut changed = false;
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
                changed = true;
            }
        }
        if let Some(thread) = &mut self.thread {
            if thread.pane.key == key {
                thread.pane.row = conversation.clone();
                changed = true;
            }
        }
        if self.nav_apply_row(&key, &conversation) {
            changed = true;
        }
        if changed {
            self.clamp_inbox_scroll();
            self.mark_watch_dirty(now);
        }
        changed
    }

    fn apply_thread_started(
        &mut self,
        parent: Key,
        root_id: String,
        created: Conversation,
        now: Instant,
    ) -> bool {
        let Some(open) = &self.open else {
            return false;
        };
        if open.key != parent {
            return false;
        }
        let Some(root) = open
            .messages
            .iter()
            .find(|message| message.id == root_id)
            .cloned()
        else {
            return false;
        };
        let summary = ThreadSummary {
            id: created.key.id.clone(),
            replies: 0,
            last: 0,
            participants: Vec::new(),
            unread: 0,
        };
        if let Some(open) = &mut self.open {
            if let Some(message) = open.messages.iter_mut().find(|message| message.id == root_id) {
                message.thread = Some(summary.clone());
            }
        }
        let mut root = root;
        root.thread = Some(summary);
        self.open_thread_pane(root, created.key.id, now);
        true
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
        mut page: Vec<Message>,
        last_read: Option<String>,
        older: bool,
        newer: bool,
        now: Instant,
    ) -> bool {
        let Some(target) = self.pane_target_by_key(&key) else {
            return false;
        };
        let (width, height) = self.message_dims_for_pane(target).unwrap_or((1, 1));
        let unix = unix_now();
        let show_spoilers = self.show_spoilers;
        let old_total = {
            let pane = match target {
                FocusPane::Conversation => self.open.as_ref(),
                FocusPane::Thread => self.thread.as_ref().map(|thread| &thread.pane),
            };
            match pane {
                Some(pane) => {
                    let opts = messages::LayoutOptions {
                        show_spoilers,
                        media: Some(&self.media),
                        account: Some(pane.key.account()),
                    };
                    messages::layout_pane_with(pane, width, unix, &opts)
                        .lines
                        .len()
                }
                None => 0,
            }
        };
        let outcome = {
            let media = &self.media;
            let pane = match target {
                FocusPane::Conversation => self.open.as_mut(),
                FocusPane::Thread => self.thread.as_mut().map(|thread| &mut thread.pane),
            };
            let Some(pane) = pane else {
                return false;
            };
            if pane.key != key {
                return false;
            }
            if target == FocusPane::Thread {
                if let Some(root_id) = pane.root.as_ref().map(|root| root.id.clone()) {
                    page.retain(|message| message.id != root_id);
                }
            }
            let was_loaded = pane.loaded;
            let mut held = std::mem::take(&mut pane.messages);
            if target == FocusPane::Thread {
                if let Some(root_id) = pane.root.as_ref().map(|root| root.id.clone()) {
                    held.retain(|message| message.id != root_id);
                }
            }
            let Some(merged) = crate::message_merge::merge(
                held,
                pane.older,
                pane.newer,
                &Page::Newest,
                page,
                older,
                newer,
            ) else {
                return false;
            };
            let opts = messages::LayoutOptions {
                show_spoilers,
                media: Some(media),
                account: Some(pane.key.account()),
            };
            let new_total =
                messages::layout_with_root(pane.root.as_ref(), &merged.messages, width, unix, &opts)
                    .lines
                    .len();
            if was_loaded && pane.offset_from_bottom > 0 && new_total != old_total {
                if new_total > old_total {
                    pane.offset_from_bottom += new_total - old_total;
                } else {
                    pane.offset_from_bottom = pane
                        .offset_from_bottom
                        .saturating_sub(old_total - new_total);
                }
            }
            pane.messages = merged.messages;
            pane.last_read = last_read;
            pane.loaded = true;
            pane.older = merged.older;
            pane.newer = merged.newer;
            pane.loading_newest = false;
            let ask_again = pane.refresh_newest;
            pane.refresh_newest = false;
            let opts = messages::LayoutOptions {
                show_spoilers,
                media: Some(media),
                account: Some(pane.key.account()),
            };
            let total = messages::layout_pane_with(pane, width, unix, &opts)
                .lines
                .len();
            pane.offset_from_bottom = pane
                .offset_from_bottom
                .min(total.saturating_sub(height));
            if ask_again {
                pane.loading_newest = true;
            }
            (ask_again, merged.replaced)
        };
        let (ask_again, replaced) = outcome;
        self.remap_message_references(&key, &replaced);
        if target == FocusPane::Conversation {
            let root_id = self
                .thread
                .as_ref()
                .filter(|thread| thread.parent == key)
                .and_then(|thread| thread.pane.root.as_ref().map(|root| root.id.clone()));
            if let Some(root_id) = root_id {
                let updated = self
                    .open
                    .as_ref()
                    .and_then(|open| open.messages.iter().find(|message| message.id == root_id).cloned());
                if let (Some(updated), Some(thread)) = (updated, self.thread.as_mut()) {
                    thread.pane.root = Some(updated);
                }
            }
        }
        if ask_again {
            self.ask(
                Tag::MessagesNewest { key: key.clone() },
                Request::Messages {
                    conversation: key.clone(),
                    page: Page::Newest,
                    limit: PAGE_LIMIT,
                },
            );
        }
        self.maybe_load_older_for_key(&key);
        self.maybe_mark_read(now);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_older(
        &mut self,
        key: Key,
        anchor: String,
        mut page: Vec<Message>,
        last_read: Option<String>,
        older: bool,
        newer: bool,
        now: Instant,
    ) -> bool {
        let Some(target) = self.pane_target_by_key(&key) else {
            return false;
        };
        let (width, height) = self.message_dims_for_pane(target).unwrap_or((1, 1));
        let unix = unix_now();
        let show_spoilers = self.show_spoilers;
        let old_total = {
            let pane = match target {
                FocusPane::Conversation => self.open.as_ref(),
                FocusPane::Thread => self.thread.as_ref().map(|thread| &thread.pane),
            };
            match pane {
                Some(pane) => {
                    let opts = messages::LayoutOptions {
                        show_spoilers,
                        media: Some(&self.media),
                        account: Some(pane.key.account()),
                    };
                    messages::layout_pane_with(pane, width, unix, &opts)
                        .lines
                        .len()
                }
                None => 0,
            }
        };
        let outcome = {
            let media = &self.media;
            let pane = match target {
                FocusPane::Conversation => self.open.as_mut(),
                FocusPane::Thread => self.thread.as_mut().map(|thread| &mut thread.pane),
            };
            let Some(pane) = pane else {
                return false;
            };
            if pane.key != key {
                return false;
            }
            let root_id = pane.root.as_ref().map(|root| root.id.clone());
            let anchor_is_root = root_id.as_deref() == Some(anchor.as_str());
            if !pane.messages.iter().any(|message| message.id == anchor) && !anchor_is_root {
                pane.loading_older = false;
                return false;
            }
            if target == FocusPane::Thread {
                if let Some(root_id) = root_id.clone() {
                    page.retain(|message| message.id != root_id);
                }
            }
            let was_loaded = pane.loaded;
            let held = std::mem::take(&mut pane.messages);
            let Some(merged) = crate::message_merge::merge(
                held,
                pane.older,
                pane.newer,
                &Page::Before { id: anchor },
                page,
                older,
                newer,
            ) else {
                pane.loading_older = false;
                return false;
            };
            let opts = messages::LayoutOptions {
                show_spoilers,
                media: Some(media),
                account: Some(pane.key.account()),
            };
            let new_total =
                messages::layout_with_root(pane.root.as_ref(), &merged.messages, width, unix, &opts)
                    .lines
                    .len();
            if was_loaded && pane.offset_from_bottom > 0 && new_total != old_total {
                if new_total > old_total {
                    pane.offset_from_bottom += new_total - old_total;
                } else {
                    pane.offset_from_bottom = pane
                        .offset_from_bottom
                        .saturating_sub(old_total - new_total);
                }
            }
            let total = new_total;
            pane.offset_from_bottom = pane
                .offset_from_bottom
                .min(total.saturating_sub(height));
            pane.messages = merged.messages;
            if let Some(last_read) = last_read {
                pane.last_read = Some(last_read);
            }
            pane.older = merged.older;
            pane.newer = merged.newer;
            pane.loading_older = false;
            merged.replaced
        };
        self.remap_message_references(&key, &outcome);
        self.maybe_mark_read(now);
        true
    }

    fn on_open_chooser_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return true;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('k') {
            self.open_chooser = None;
            let _ = search::open(self);
            return true;
        }
        let Some(chooser) = self.open_chooser.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.open_chooser = None;
                true
            }
            KeyCode::Up | KeyCode::Char('k') => chooser.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => chooser.move_by(1),
            KeyCode::PageUp => chooser.move_by(-5),
            KeyCode::PageDown => chooser.move_by(5),
            KeyCode::Enter => {
                let item = chooser.current().cloned();
                if let Some(item) = item {
                    self.open_chooser = None;
                    self.activate_open_item(item, true, now)
                } else {
                    self.open_chooser = None;
                    true
                }
            }
            _ => false,
        }
    }

    fn open_selected_message_target(&mut self, now: Instant) -> bool {
        let Some(pane) = self.active_pane() else {
            self.status_note = None;
            self.notice = Some("Open a conversation first.".to_owned());
            return true;
        };
        let account = pane.key.account();
        let Some(message) = self.selected_message().cloned() else {
            self.status_note = None;
            self.notice = Some("Select a message first.".to_owned());
            return true;
        };
        let items = open::items_for_message(&message, &account, self.show_spoilers);
        if items.is_empty() {
            let revealed = if self.show_spoilers {
                Vec::new()
            } else {
                open::items_for_message(&message, &account, true)
            };
            self.status_note = None;
            self.notice = Some(if !revealed.is_empty() {
                "Reveal the spoiler before opening it.".to_owned()
            } else if message.call.is_some() {
                "Calls are not opened here.".to_owned()
            } else if message
                .attachments
                .iter()
                .any(|attachment| !attachment.spoiler && open::out_of_scope(attachment))
            {
                "Audio and video are not opened here.".to_owned()
            } else {
                "This message has no link or file to open.".to_owned()
            });
            return true;
        }
        if items.len() == 1 {
            let item = items.into_iter().next().unwrap_or_else(|| unreachable!());
            if let open::OpenItem::Link(link) = &item {
                if link.confirm {
                    self.notice = None;
                    self.status_note = None;
                    self.open_chooser = Some(open::Chooser::new(vec![item]));
                    return true;
                }
            }
            return self.activate_open_item(item, false, now);
        }
        self.notice = None;
        self.status_note = None;
        self.open_chooser = Some(open::Chooser::new(items));
        true
    }

    fn activate_open_item(&mut self, item: open::OpenItem, from_chooser: bool, now: Instant) -> bool {
        match item {
            open::OpenItem::Link(link) => {
                if !from_chooser && link.confirm {
                    self.notice = None;
                    self.status_note = None;
                    self.open_chooser = Some(open::Chooser::new(vec![open::OpenItem::Link(link)]));
                    return true;
                }
                match open::launch_url(&mut *self.launcher, &link.target) {
                    Ok(()) => {
                        self.notice = None;
                        self.status_note = Some(format!("Opened {}", link.target));
                    }
                    Err(err) => {
                        self.status_note = None;
                        self.notice = Some(err);
                    }
                }
                true
            }
            open::OpenItem::File(target) => self.open_file_target(target, now),
        }
    }

    fn open_file_target(&mut self, target: open::FileTarget, _now: Instant) -> bool {
        match target.safety {
            open::FileSafety::Safe => {}
            open::FileSafety::Dangerous => {
                self.status_note = None;
                self.notice = Some(format!("Not opened: {} can run code.", target.name));
                return true;
            }
            open::FileSafety::Unknown => {
                self.status_note = None;
                self.notice = Some(format!(
                    "Not opened: {} is not a known safe file type.",
                    target.name
                ));
                return true;
            }
        }
        let effective = self.media.effective(&target.account, &target.file);
        if let Some(path) = effective
            .path
            .clone()
            .or_else(|| target.file.path.clone())
            .filter(|path| !path.is_empty())
        {
            return self.launch_file_target(&target, &path, false);
        }
        let key = (target.account.clone(), target.file.id.clone());
        if self.pending_open.contains_key(&key) {
            self.notice = None;
            self.status_note = Some(format!("Fetching {}…", target.name));
            return true;
        }
        let retry = effective.failed.is_some() || target.file.failed.is_some();
        self.pending_open
            .insert(key, PendingOpen { target: target.clone() });
        self.notice = None;
        self.status_note = Some(format!("Fetching {}…", target.name));
        let ids = vec![target.file.id.clone()];
        self.ask(
            Tag::Fetch {
                account: target.account.clone(),
                ids: ids.clone(),
            },
            Request::Fetch {
                account: target.account,
                ids,
                size: None,
                retry,
                span: None,
            },
        );
        true
    }

    fn launch_file_target(&mut self, target: &open::FileTarget, path: &str, fetched: bool) -> bool {
        match open::launch_file(&mut *self.launcher, &self.open_dir, path, &target.disk_name) {
            Ok(_) => {
                self.notice = None;
                self.status_note = Some(format!(
                    "{} {}",
                    if fetched { "Fetched and opened" } else { "Opened" },
                    target.name
                ));
            }
            Err(err) => {
                self.status_note = None;
                self.notice = Some(format!("Couldn't open {}: {err}", target.name));
            }
        }
        true
    }

    fn settle_pending_open(&mut self, account: &AccountKey, file: &MediaFile) -> bool {
        let key = (account.clone(), file.id.clone());
        let Some(target) = self.pending_open.get(&key).map(|pending| pending.target.clone()) else {
            return false;
        };
        let effective = self.media.effective(account, file);
        if let Some(path) = effective
            .path
            .clone()
            .or_else(|| file.path.clone())
            .filter(|path| !path.is_empty())
        {
            self.pending_open.remove(&key);
            return self.launch_file_target(&target, &path, true);
        }
        if let Some(reason) = effective
            .failed
            .clone()
            .or_else(|| file.failed.clone())
            .filter(|reason| !reason.is_empty())
        {
            self.pending_open.remove(&key);
            self.status_note = None;
            self.notice = Some(format!("Couldn't fetch {}: {reason}", target.name));
            return true;
        }
        false
    }

    fn pending_fetch_failed(
        &mut self,
        account: &AccountKey,
        ids: &[String],
        words: &str,
    ) -> Option<String> {
        let mut first = None;
        for id in ids {
            if let Some(pending) = self
                .pending_open
                .remove(&(account.clone(), id.clone()))
            {
                if first.is_none() {
                    first = Some(format!("Couldn't fetch {}: {words}", pending.target.name));
                }
            }
        }
        first
    }
}

fn thread_root(message: &Message) -> bool {
    message.state == SendState::Sent
        && message.reply_to.is_none()
        && !message.deleted
        && matches!(
            message.kind,
            protocol::MessageKind::Normal | protocol::MessageKind::Unsupported { .. }
        )
}

/// Mirrors the desktop client's `starts_thread`: account capabilities and the parent kind
/// decide whether a message with no thread yet can start one.
fn starts_thread(message: &Message, caps: &Capabilities, kind: ConversationKind) -> bool {
    if !caps.threads
        || !thread_root(message)
        || matches!(
            kind,
            ConversationKind::Thread | ConversationKind::Voice | ConversationKind::Forum
        )
    {
        return false;
    }
    caps.direct_threads
        || matches!(
            kind,
            ConversationKind::Channel | ConversationKind::Announcement
        )
}

/// The thread conversation key for a root that already names its thread or whose network
/// identifies a thread by the parent and root ids (Slack, Tiny, Mattermost, Teams).
fn derived_thread_key(conversation: &Key, kind: ConversationKind, root: &Message) -> Option<Key> {
    let caps = Capabilities {
        threads: matches!(
            conversation.network,
            Network::Slack | Network::Teams | Network::Discord | Network::Tiny | Network::Mattermost
        ),
        direct_threads: matches!(conversation.network, Network::Slack | Network::Mattermost),
        ..Capabilities::default()
    };
    let id = if let Some(thread) = &root.thread {
        thread.id.clone()
    } else if starts_thread(root, &caps, kind) {
        match conversation.network {
            Network::Slack | Network::Tiny | Network::Mattermost
                if !conversation.id.contains(':') && !root.id.contains(':') =>
            {
                format!("{}:{}", conversation.id, root.id)
            }
            Network::Teams
                if !conversation.id.contains(";messageid=")
                    && !root.id.contains(";messageid=") =>
            {
                format!("{};messageid={}", conversation.id, root.id)
            }
            _ => return None,
        }
    } else {
        return None;
    };
    Some(Key {
        id,
        ..conversation.clone()
    })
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
        Tag::StartThread { .. } => "start that thread",
        Tag::PreviewChannel { .. } => "preview that channel",
        Tag::Join { .. } => "join that channel",
        Tag::ChannelAction { kind, .. } => match kind {
            crate::channel::ActionKind::Mute => "change notifications",
            crate::channel::ActionKind::Star => "star that conversation",
            crate::channel::ActionKind::MarkRead => "mark that read",
            crate::channel::ActionKind::Leave => "leave that conversation",
        },
        Tag::BrowseChannels { .. } => "browse channels",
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
    fn watch_carries_the_shell_id_and_is_reasserted_before_chatds_ttl() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.mark_watch_dirty(now);
        let sent_at = now + Duration::from_secs(1);
        app.on_timer(sent_at);
        let asks = app.drain_requests();
        let first = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Watch(watching) => Some(watching.clone()),
                _ => None,
            })
            .expect("first watch");
        assert_eq!(first.client, app.client);
        assert!(first.client.starts_with("tui-"));

        // Unchanged watching is not resent until the refresh deadline.
        app.on_timer(sent_at + WATCH_REFRESH - Duration::from_millis(1));
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Watch(_))));
        app.on_timer(sent_at + WATCH_REFRESH);
        let asks = app.drain_requests();
        let again = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Watch(watching) => Some(watching.clone()),
                _ => None,
            })
            .expect("watch reasserted");
        assert_eq!(again, first);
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
    fn unread_toggle_combines_with_network_filter_and_survives_live_updates_reconnects_and_paging() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Slack), account(Network::Discord)];
        app.inbox.network = Some(Network::Slack);
        app.inbox.rows = vec![conversation_on(Network::Slack, "random")];
        app.inbox.loaded = true;
        app.inbox.counts.unread = 4;
        let _ = app.drain_requests();

        app.update(Msg::Key(key_event(KeyCode::Char('u'), KeyModifiers::NONE)), now);
        assert_eq!(app.inbox.filter, InboxFilter::Unread);
        assert_eq!(app.inbox.network, Some(Network::Slack));
        assert_eq!(app.inbox.counts.unread, 4);
        assert!(!app.inbox.loaded);
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Inbox { .. }))
            .expect("unread request");
        assert!(matches!(
            ask.request,
            Request::Inbox {
                network: Some(Network::Slack),
                filter: InboxFilter::Unread,
                offset: 0,
                ..
            }
        ));
        let tag = ask.tag.clone();
        app.on_answer(
            tag,
            Ok(Response::Conversations {
                conversations: vec![conversation_on(Network::Slack, "random")],
                total: 150,
                counts: InboxCounts {
                    unread: 4,
                    ..Default::default()
                },
            }),
            now,
        );
        // Paging keeps the Unread filter and asks from the server's page offset.
        let asks = app.drain_requests();
        let more = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Inbox { offset: 1, .. }))
            .expect("next unread page");
        assert!(matches!(
            more.request,
            Request::Inbox {
                network: Some(Network::Slack),
                filter: InboxFilter::Unread,
                offset: 1,
                ..
            }
        ));
        let _ = app.drain_requests();
        // A live reload and a reconnect both keep the filter.
        app.update(
            Msg::Changes {
                reset: true,
                changes: Vec::new(),
            },
            now,
        );
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox {
                filter: InboxFilter::Unread,
                ..
            }
        )));
        app.update(Msg::Disconnected, now);
        let status = StatusData {
            networks: Vec::new(),
            accounts: vec![account(Network::Slack), account(Network::Discord)],
            keychain: protocol::Keychain::default(),
            started: 2,
        };
        app.update(Msg::Status(status), now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox {
                network: Some(Network::Slack),
                filter: InboxFilter::Unread,
                ..
            }
        )));
        // Toggling again returns to All with the network filter still applied.
        app.update(Msg::Key(key_event(KeyCode::Char('u'), KeyModifiers::NONE)), now);
        assert_eq!(app.inbox.filter, InboxFilter::All);
        assert_eq!(app.inbox.network, Some(Network::Slack));
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox {
                network: Some(Network::Slack),
                filter: InboxFilter::All,
                ..
            }
        )));
    }

    #[test]
    fn reading_an_open_conversation_under_unread_keeps_selection_and_open_pane() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Discord)];
        app.inbox.filter = InboxFilter::Unread;
        let a = conversation_on(Network::Discord, "a");
        let mut b = conversation_on(Network::Discord, "b");
        b.unread = 2;
        let c = conversation_on(Network::Discord, "c");
        app.inbox.rows = vec![a.clone(), b.clone(), c.clone()];
        app.inbox.page_len = 3;
        app.inbox.total = 3;
        app.inbox.loaded = true;
        app.inbox.selected = 1;
        app.open_conversation(b.clone(), now);
        let _ = app.drain_requests();
        let tag = app
            .inbox
            .epoch;
        let _ = tag;
        app.apply_inbox_page(
            false,
            vec![a.clone(), c.clone()],
            2,
            InboxCounts {
                unread: 1,
                ..Default::default()
            },
            now,
        );
        assert_eq!(app.inbox.rows.len(), 3);
        assert_eq!(
            app.inbox.rows[app.inbox.selected].key,
            b.key,
            "the read row keeps the selection"
        );
        assert_eq!(app.inbox.rows[app.inbox.selected].unread, 0);
        assert_eq!(app.open.as_ref().map(|pane| pane.key.clone()), Some(b.key.clone()));
    }

    #[test]
    fn apps_row_opens_lists_apps_and_esc_goes_back() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Discord)];
        let mut bot = conversation_on(Network::Discord, "Deploybot");
        bot.bot = true;
        bot.unread = 2;
        bot.updated = 100;
        app.inbox.rows = vec![conversation_on(Network::Discord, "Ada"), bot.clone()];
        app.inbox.page_len = 2;
        app.inbox.total = 2;
        app.inbox.loaded = true;
        let rows = ui::sidebar::inbox_rows(&app);
        let apps_index = rows
            .iter()
            .position(|row| matches!(row, ui::sidebar::InboxRow::Apps(_)))
            .expect("Apps row shown while unread");
        app.inbox.selected = apps_index;
        let _ = app.drain_requests();

        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(app.inbox.apps_open);
        let listed = ui::sidebar::inbox_rows(&app);
        assert!(listed
            .iter()
            .any(|row| matches!(row, ui::sidebar::InboxRow::App(row) if row.key == bot.key)));
        // Select the listed app and open it with Enter.
        let bot_index = listed
            .iter()
            .position(|row| matches!(row, ui::sidebar::InboxRow::App(row) if row.key == bot.key))
            .unwrap();
        app.select_inbox_to(bot_index, now);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.open.as_ref().map(|pane| pane.key.clone()), Some(bot.key.clone()));
        // Esc closes the conversation, then the next Esc folds the Apps row back.
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(app.open.is_none());
        assert!(app.inbox.apps_open);
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(!app.inbox.apps_open);
        let folded = ui::sidebar::inbox_rows(&app);
        assert!(folded.iter().all(|row| !matches!(row, ui::sidebar::InboxRow::App(_))));

        // Clicking the Apps row opens it too, and clicking an app opens that conversation.
        app.inbox.selected = apps_index;
        let panes = ui::panes_for(&app);
        let inner = ui::inner(panes.conversations);
        let col = inner.x + 1;
        let click_row = inner.y + apps_index as u16;
        app.update(
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row: click_row,
                modifiers: KeyModifiers::NONE,
            }),
            now,
        );
        assert!(app.inbox.apps_open);
        let listed = ui::sidebar::inbox_rows(&app);
        let bot_index = listed
            .iter()
            .position(|row| matches!(row, ui::sidebar::InboxRow::App(row) if row.key == bot.key))
            .unwrap();
        app.update(
            Msg::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: col,
                row: inner.y + bot_index as u16,
                modifiers: KeyModifiers::NONE,
            }),
            now,
        );
        assert_eq!(app.open.as_ref().map(|pane| pane.key.clone()), Some(bot.key));
    }

    #[test]
    fn palette_still_finds_folded_bots() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.accounts = vec![account(Network::Discord)];
        let mut bot = conversation_on(Network::Discord, "Deploybot");
        bot.bot = true;
        app.inbox.rows = vec![bot.clone()];
        app.inbox.loaded = true;
        ui::search::open(&mut app);
        let asks = app.drain_requests();
        let seq = asks
            .iter()
            .find_map(|ask| match ask.tag {
                Tag::Find { seq } => Some(seq),
                _ => None,
            })
            .expect("palette Find request");
        assert!(ui::search::on_find(&mut app, seq, vec![bot.clone()]));
        let entries = app.search.entries(&app);
        assert!(entries
            .iter()
            .any(|entry| matches!(entry, ui::search::Entry::Conversation(row) if row.key == bot.key)));
        app.search.selected = entries
            .iter()
            .position(|entry| matches!(entry, ui::search::Entry::Conversation(row) if row.key == bot.key))
            .unwrap();
        let _ = now;
    }

    fn app_browsing_space(network: Network, can_browse: bool) -> (App, Key) {
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        let mut acc = account(network);
        acc.can.browse_channels = can_browse;
        app.accounts = vec![acc];
        let account = AccountKey {
            network,
            account: "1".into(),
        };
        let space = Key::new(&account, "s1");
        app.nav.view = ui::sidebar::View::Tree {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        (app, space)
    }

    fn browsed(account: &AccountKey, id: &str, name: &str, joined: bool) -> protocol::BrowsedChannel {
        protocol::BrowsedChannel {
            key: Key::new(account, id),
            name: name.to_owned(),
            topic: String::new(),
            members: 0,
            joined,
            private: false,
            archived: false,
        }
    }

    #[test]
    fn channel_browser_requires_the_browse_channels_capability() {
        let now = Instant::now();
        let (mut app, space) = app_browsing_space(Network::Slack, true);
        app.update(Msg::Key(key_event(KeyCode::Char('b'), KeyModifiers::NONE)), now);
        assert!(app.browse.open);
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::BrowseChannels { .. }))
            .expect("channel browser request");
        assert!(matches!(
            &ask.request,
            Request::BrowseChannels { space: s, query, cursor: None, limit }
                if *s == space && query.is_empty() && *limit == ui::browse::BROWSE_LIMIT
        ));
        assert!(matches!(
            &ask.tag,
            Tag::BrowseChannels { space: s, append: false, .. } if *s == space
        ));

        let (mut refused, _) = app_browsing_space(Network::Discord, false);
        refused.update(Msg::Key(key_event(KeyCode::Char('b'), KeyModifiers::NONE)), now);
        assert!(!refused.browse.open);
        assert!(refused
            .notice
            .as_deref()
            .is_some_and(|words| words.contains("can't browse channels")));
        assert!(refused
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::BrowseChannels { .. })));
    }

    #[test]
    fn channel_browser_filters_by_query_and_pages_with_its_cursor() {
        let now = Instant::now();
        let (mut app, space) = app_browsing_space(Network::Slack, true);
        let account = app.accounts[0].key.clone();
        ui::browse::open(&mut app, now);
        let asks = app.drain_requests();
        let tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::BrowseChannels { .. }))
            .unwrap()
            .tag
            .clone();
        let old_epoch = app.browse.epoch;
        app.update(
            Msg::Answer {
                tag: tag.clone(),
                result: Ok(Box::new(Response::BrowsedChannels {
                    channels: vec![browsed(&account, "c0", "#old", true)],
                    cursor: None,
                })),
            },
            now,
        );
        assert_eq!(app.browse.channels.len(), 1);

        // Typing in the filter asks chatd with the query and ignores the old epoch.
        app.update(Msg::Key(key_event(KeyCode::Char('g'), KeyModifiers::NONE)), now);
        assert_eq!(app.browse.query, "g");
        let asks = app.drain_requests();
        let query_ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::BrowseChannels { .. }))
            .expect("filtered request");
        assert!(matches!(
            &query_ask.request,
            Request::BrowseChannels { space: s, query, cursor: None, .. }
                if *s == space && query == "g"
        ));
        let query_tag = query_ask.tag.clone();
        assert!(matches!(
            &query_tag,
            Tag::BrowseChannels { epoch, append: false, .. } if *epoch > old_epoch
        ));
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(Response::BrowsedChannels {
                    channels: vec![browsed(&account, "stale", "#stale", true)],
                    cursor: None,
                })),
            },
            now,
        );
        assert!(app.browse.channels.is_empty());
        let channels = vec![
            browsed(&account, "g0", "#g0", true),
            browsed(&account, "g1", "#g1", false),
            browsed(&account, "g2", "#g2", true),
            browsed(&account, "g3", "#g3", false),
        ];
        app.update(
            Msg::Answer {
                tag: query_tag,
                result: Ok(Box::new(Response::BrowsedChannels {
                    channels,
                    cursor: Some("20".into()),
                })),
            },
            now,
        );
        assert_eq!(app.browse.channels.len(), 4);
        let _ = app.drain_requests();
        for _ in 0..3 {
            app.update(Msg::Key(key_event(KeyCode::Down, KeyModifiers::NONE)), now);
        }
        let asks = app.drain_requests();
        let more = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::BrowseChannels { cursor: Some(_), .. }))
            .expect("next channel page");
        assert!(matches!(
            &more.request,
            Request::BrowseChannels { space: s, query, cursor: Some(cursor), .. }
                if *s == space && query == "g" && cursor == "20"
        ));
        assert!(matches!(
            &more.tag,
            Tag::BrowseChannels { append: true, epoch, .. } if *epoch == app.browse.epoch
        ));
        let more_tag = more.tag.clone();
        app.update(
            Msg::Answer {
                tag: more_tag,
                result: Ok(Box::new(Response::BrowsedChannels {
                    channels: vec![
                        browsed(&account, "g3", "#g3", false),
                        browsed(&account, "g4", "#g4", true),
                    ],
                    cursor: None,
                })),
            },
            now,
        );
        assert_eq!(app.browse.channels.len(), 5);
        assert_eq!(app.browse.channels[4].name, "#g4");
    }

    #[test]
    fn joined_channel_opens_directly_and_unjoined_opens_a_read_only_preview() {
        let now = Instant::now();
        let (mut app, _space) = app_browsing_space(Network::Slack, true);
        let account = app.accounts[0].key.clone();
        let joined = browsed(&account, "general", "#general", true);
        let unjoined = browsed(&account, "random", "#random", false);
        let load = |app: &mut App| {
            ui::browse::open(app, now);
            let asks = app.drain_requests();
            let tag = asks
                .iter()
                .find(|ask| matches!(ask.tag, Tag::BrowseChannels { .. }))
                .unwrap()
                .tag
                .clone();
            app.update(
                Msg::Answer {
                    tag,
                    result: Ok(Box::new(Response::BrowsedChannels {
                        channels: vec![joined.clone(), unjoined.clone()],
                        cursor: None,
                    })),
                },
                now,
            );
            let _ = app.drain_requests();
        };

        load(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert!(!app.browse.open);
        assert_eq!(app.open.as_ref().unwrap().key, joined.key);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, .. } if *conversation == joined.key
        )));
        assert!(asks.iter().all(|ask| !matches!(
            ask.request,
            Request::PreviewChannel { .. } | Request::Join { .. }
        )));

        load(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Down, KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::PreviewChannel { conversation } if *conversation == unjoined.key
        )));
        assert!(asks.iter().all(|ask| !matches!(
            ask.request,
            Request::Messages { .. } | Request::Join { .. } | Request::MarkRead { .. }
        )));
        let mut preview_row = Conversation::new(
            unjoined.key.clone(),
            ConversationKind::Channel,
            "#random",
        );
        preview_row.joined = false;
        preview_row.read_only = true;
        app.update(
            Msg::Answer {
                tag: Tag::PreviewChannel {
                    key: unjoined.key.clone(),
                },
                result: Ok(Box::new(Response::Conversation {
                    conversation: preview_row,
                })),
            },
            now,
        );
        assert!(app.open.as_ref().is_some_and(|pane| !pane.row.joined));
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, .. } if *conversation == unjoined.key
        )));
        app.update(
            Msg::Answer {
                tag: Tag::MessagesNewest {
                    key: unjoined.key.clone(),
                },
                result: Ok(Box::new(Response::Messages {
                    conversation: unjoined.key.clone(),
                    messages: vec![Message::plain("m1", "Ada", "hello", 1, false)],
                    last_read: None,
                    older: false,
                    newer: false,
                })),
            },
            now,
        );
        let asks = app.drain_requests();
        assert!(asks
            .iter()
            .all(|ask| !matches!(ask.tag, Tag::MarkRead { .. })));
        {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
            terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
            let buffer = terminal.backend().buffer();
            let width = usize::from(buffer.area.width);
            let screen: String = buffer
                .content()
                .chunks(width)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(screen.contains("Previewing #random"), "{screen}");
            assert!(screen.contains("read-only"), "{screen}");
            assert!(screen.contains("Press J to join"), "{screen}");
        }

        // The composer cannot be focused or sent to while previewing.
        app.update(Msg::Key(key_event(KeyCode::Char('i'), KeyModifiers::NONE)), now);
        assert!(!app.composer.focused);
        assert!(app.notice.as_deref().is_some_and(|words| words.contains("Preview only")));
        app.update(Msg::Key(key_event(KeyCode::Char('i'), KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        let asks = app.drain_requests();
        assert!(asks.iter().all(|ask| !matches!(
            ask.request,
            Request::Send { .. } | Request::Typing { .. } | Request::Join { .. }
        )));
        assert!(!app.browse.open);

        // J asks first; Esc cancels without a Join, and y sends Join.
        app.update(Msg::Key(key_event(KeyCode::Char('J'), KeyModifiers::NONE)), now);
        assert!(app.composer.has_confirm());
        {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
            terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
            let buffer = terminal.backend().buffer();
            let width = usize::from(buffer.area.width);
            let screen: String = buffer
                .content()
                .chunks(width)
                .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(screen.contains("Join this channel?"), "{screen}");
        }
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Join { .. })));
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(!app.composer.has_confirm());
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Join { .. })));
        app.update(Msg::Key(key_event(KeyCode::Char('J'), KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Char('y'), KeyModifiers::NONE)), now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Join { conversation } if *conversation == unjoined.key
        )));
        assert!(asks.iter().all(|ask| !matches!(ask.request, Request::Send { .. })));
        let mut joined_row = Conversation::new(
            unjoined.key.clone(),
            ConversationKind::Channel,
            "#random",
        );
        joined_row.joined = true;
        app.update(
            Msg::Answer {
                tag: Tag::Join {
                    conversation: unjoined.key.clone(),
                },
                result: Ok(Box::new(Response::Conversation {
                    conversation: joined_row,
                })),
            },
            now,
        );
        assert!(app.open.as_ref().is_some_and(|pane| pane.row.joined));
        app.update(Msg::Key(key_event(KeyCode::Char('i'), KeyModifiers::NONE)), now);
        assert!(app.composer.focused);
    }

    #[test]
    fn status_hints_name_the_browsing_views_and_channel_browser() {
        let app = App::new(160, 30);
        let (hint, _) = ui::right_words(&app);
        assert!(hint.contains("n home"), "{hint}");
        assert!(hint.contains("f folders"), "{hint}");
        assert!(hint.contains("s spaces"), "{hint}");
        assert!(hint.contains("b channels"), "{hint}");
        let mut app = App::new(160, 30);
        app.nav.view = ui::sidebar::View::Spaces {
            network: Network::Slack,
            folder: None,
        };
        let (hint, _) = ui::right_words(&app);
        assert!(hint.contains("Esc back"), "{hint}");
        assert!(hint.contains("b channels"), "{hint}");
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

        // A network filter while the draft is parked leaves the draft untouched.
        app.update(
            Msg::Key(key_event(KeyCode::Char('1'), KeyModifiers::ALT)),
            now,
        );
        assert_eq!(app.inbox.network, Some(Network::Discord));
        let _ = app.drain_requests();
        assert_eq!(app.composer_draft(&alpha_key).as_deref(), Some("half typed"));

        // Leaving the conversation and browsing the list views keeps it too.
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
    fn mouse_click_on_the_network_bar_filters_like_the_digit_keys() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Slack), account(Network::Discord)];
        let panes = ui::panes_for(&app);
        let col_for = |app: &App, wanted: ui::sidebar::FilterTarget| {
            (panes.bar.x..panes.bar.right())
                .find(|&col| {
                    ui::sidebar::bar_at(app, panes.bar, col, panes.bar.y) == Some(wanted)
                })
                .expect("entry on the bar")
        };
        let row = panes.bar.y;
        let discord = col_for(&app, ui::sidebar::FilterTarget::Network(Network::Discord));
        let _ = app.drain_requests();
        app.update(click_msg(discord, row), now);
        assert_eq!(app.inbox.network, Some(Network::Discord));
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox { network: Some(Network::Discord), .. }
        )));
        assert!(no_send_delete_or_direct(&asks));
        // Clicking the active network again is the same as pressing its digit again: no change.
        let discord = col_for(&app, ui::sidebar::FilterTarget::Network(Network::Discord));
        app.update(click_msg(discord, row), now);
        assert_eq!(app.inbox.network, Some(Network::Discord));
        assert!(app.drain_requests().is_empty());
        // Clicking 0 All clears the filter, like pressing 0.
        let all = col_for(&app, ui::sidebar::FilterTarget::All);
        app.update(click_msg(all, row), now);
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
        assert_eq!((panes.conversations.width, panes.messages.width), (32, 68));
        let row = 4;
        let border = panes.conversations.right() - 1;
        // Pressing the border starts a drag and clicks nothing behind it.
        assert!(!app.update(click_msg(border, row), now));
        assert!(app.open.is_none());
        assert_eq!(app.inbox.selected, 0);
        assert!(app.drain_requests().is_empty());
        // Dragging right widens the conversation list, taking width from the message pane.
        assert!(app.update(drag_msg(border + 6, row), now));
        let resized = ui::panes_for(&app);
        assert_eq!((resized.conversations.width, resized.messages.width), (38, 62));
        assert!(app.open.is_none());
        assert_eq!(app.inbox.selected, 0);
        assert!(app.drain_requests().is_empty());
        // Dragging past the minimum message width clamps; further movement does not redraw.
        assert!(app.update(drag_msg(500, row), now));
        let maxed = ui::panes_for(&app);
        assert_eq!(maxed.messages.width, crate::columns::MESSAGES_MIN);
        assert_eq!(
            maxed.conversations.width,
            100 - crate::columns::MESSAGES_MIN
        );
        assert!(!app.update(drag_msg(501, row), now), "no width change, no redraw");
        assert!(!app.update(up_msg(501, row), now));
        let saved = app.take_save_columns().expect("saved when the drag ends");
        assert_eq!(saved.conversations, maxed.conversations.width);
        assert!(app.take_save_columns().is_none());

        // Dragging left narrows the list to its minimum and keeps the message pane usable.
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        let panes = ui::panes_for(&app);
        let border = panes.conversations.right() - 1;
        assert!(!app.update(click_msg(border, row), now));
        assert!(app.update(drag_msg(border - 10, row), now));
        let resized = ui::panes_for(&app);
        assert_eq!((resized.conversations.width, resized.messages.width), (22, 78));
        assert!(app.update(drag_msg(0, row), now));
        let minned = ui::panes_for(&app);
        assert_eq!(minned.conversations.width, crate::columns::CONVERSATIONS_MIN);
        assert!(minned.messages.width >= crate::columns::MESSAGES_MIN);
        assert_eq!(minned.conversations.width + minned.messages.width, 100);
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
        let border = panes.conversations.right() - 1;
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
        let border = panes.conversations.right() - 1;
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
        assert_eq!((wide.conversations.width, wide.messages.width), (50, 70));
        app.update(Msg::Resize(60, 30), now);
        let narrow = ui::panes_for(&app);
        assert_eq!((narrow.conversations.width, narrow.messages.width), (40, 20));
        assert_eq!(app.columns, crate::columns::Columns::new(30, 50));
        // Drawing at the narrow width does not touch the stored preference.
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 30)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        assert_eq!(app.columns, crate::columns::Columns::new(30, 50));
        // Growing the terminal restores the saved preference.
        app.update(Msg::Resize(120, 30), now);
        let restored = ui::panes_for(&app);
        assert_eq!((restored.conversations.width, restored.messages.width), (50, 70));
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
        app.columns = crate::columns::Columns::new(14, 80);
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


    fn thread_summary(id: &str, replies: u32) -> ThreadSummary {
        ThreadSummary {
            id: id.into(),
            replies,
            last: 0,
            participants: Vec::new(),
            unread: 0,
        }
    }

    fn thread_app(
        network: Network,
        kind: ConversationKind,
        can: Capabilities,
    ) -> (App, Instant, Conversation, Key) {
        let now = Instant::now();
        let mut app = App::new(120, 34);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        let mut acc = account(network);
        acc.can = can;
        let key = Key::new(&acc.key, "C1");
        app.accounts = vec![acc];
        let row = Conversation::new(key.clone(), kind, "General");
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row.clone(), now);
        let _ = app.drain_requests();
        (app, now, row, key)
    }

    fn open_thread_with(
        app: &mut App,
        root: Message,
        replies: Vec<Message>,
        now: Instant,
    ) -> Key {
        let parent = app.open.as_ref().unwrap().key.clone();
        app.apply_newest(parent, vec![root], None, false, false, now);
        for ask in app.drain_requests() {
            if matches!(ask.tag, Tag::MarkRead { .. }) {
                app.on_answer(ask.tag, Ok(Response::Ok), now);
            }
        }
        app.update(Msg::Key(key_event(KeyCode::Char('T'), KeyModifiers::SHIFT)), now);
        let asks = app.drain_requests();
        let thread_key = app.thread.as_ref().expect("thread opened").pane.key.clone();
        let tag = asks
            .iter()
            .find(|ask| matches!(&ask.tag, Tag::MessagesNewest { key } if *key == thread_key))
            .map(|ask| ask.tag.clone())
            .expect("thread messages asked");
        let _ = tag;
        app.on_answer(
            Tag::MessagesNewest { key: thread_key.clone() },
            Ok(Response::Messages {
                conversation: thread_key.clone(),
                messages: replies,
                last_read: None,
                older: false,
                newer: false,
            }),
            now,
        );
        thread_key
    }

    fn screen_of(app: &App, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let w = usize::from(buffer.area.width);
        buffer
            .content()
            .chunks(w)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn opening_a_thread_pane_shows_root_replies_and_same_rendering() {
        let (mut app, now, _row, _key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let mut root = Message::plain("root", "Ada", "root text", 10, false);
        root.thread = Some(thread_summary("th-1", 2));
        let mut reply = Message::plain("r1", "Bob", "first reply", 11, false);
        reply.reply_to = Some(protocol::ReplyTo {
            id: "root".into(),
            sender: "Ada".into(),
            snippet: "root text".into(),
            person: None,
            deleted: false,
            thumb: None,
            story: false,
        });
        reply.reactions = vec![protocol::Reaction {
            emoji: "👍".into(),
            count: 1,
            mine: false,
            ..protocol::Reaction::default()
        }];
        let reply2 = Message::plain("r2", "Ada", "second reply", 12, false);
        let thread_key =
            open_thread_with(&mut app, root, vec![reply, reply2], now);
        assert_eq!(thread_key.account(), app.open.as_ref().unwrap().key.account());
        assert_eq!(thread_key.id, "th-1");
        assert_eq!(app.focus_pane, FocusPane::Thread);
        assert_eq!(app.key_context(), KeyContext::Conversation);
        assert!(app.thread.as_ref().unwrap().pane.loaded);
        let screen = screen_of(&app, 120, 34);
        assert!(screen.contains("root text"), "{screen}");
        assert!(screen.contains("first reply"), "{screen}");
        assert!(screen.contains("second reply"), "{screen}");
        assert!(screen.contains("↳ Ada: root text"), "{screen}");
        assert!(screen.contains("👍"), "{screen}");
        assert!(screen.contains("Thread"), "{screen}");
        assert!(screen.contains("Thread composer"), "{screen}");
    }

    #[test]
    fn clicking_the_replies_in_thread_line_opens_the_thread() {
        let (mut app, now, _row, _key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let mut root = Message::plain("root", "Ada", "root text", 10, false);
        root.thread = Some(thread_summary("th-1", 2));
        let parent = app.open.as_ref().unwrap().key.clone();
        app.apply_newest(parent, vec![root], None, false, false, now);
        let _ = app.drain_requests();
        let panes = ui::panes_for(&app);
        let inner = ui::inner(panes.messages);
        let pane = app.open.as_ref().unwrap();
        let laid = messages::layout_pane_with(
            pane,
            usize::from(inner.width),
            unix_now(),
            &messages::LayoutOptions {
                show_spoilers: app.show_spoilers,
                media: Some(&app.media),
                account: Some(pane.key.account()),
            },
        );
        let line = laid
            .line_thread
            .iter()
            .position(|flag| *flag)
            .expect("thread line");
        let start = laid.lines.len().saturating_sub(usize::from(inner.height));
        assert!(line >= start, "thread line visible");
        let mut app2 = app;
        let _ = app2.drain_requests();
        app2.update(click_msg(inner.x + 2, inner.y + (line - start) as u16), now);
        assert_eq!(app2.thread.as_ref().map(|t| t.pane.key.id.clone()), Some("th-1".into()));
        assert!(app2
            .drain_requests()
            .iter()
            .any(|ask| matches!(&ask.request, Request::Messages { conversation, page: Page::Newest, .. } if conversation.id == "th-1")));
    }

    #[test]
    fn thread_start_conditions_match_the_desktop_rules() {
        // Slack channel: derived parent:root key when the account allows threads.
        let caps = Capabilities { threads: true, direct_threads: true, ..Capabilities::default() };
        let (mut app, now, _row, key) = thread_app(Network::Slack, ConversationKind::Channel, caps);
        let root = Message::plain("r1", "Ada", "start here", 10, false);
        app.apply_newest(key.clone(), vec![root], None, false, false, now);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Char('T'), KeyModifiers::SHIFT)), now);
        assert_eq!(
            app.thread.as_ref().map(|t| t.pane.key.id.clone()),
            Some("C1:r1".into())
        );
        assert!(app.drain_requests().iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: Page::Newest, .. } if conversation.id == "C1:r1"
        )));

        // Discord channel: StartThread is asked with the root message.
        let done = {
            let (mut app, now, _row, key) = thread_app(
                Network::Discord,
                ConversationKind::Channel,
                Capabilities { threads: true, ..Capabilities::default() },
            );
            let root = Message::plain("r1", "Ada", "start here", 10, false);
            app.apply_newest(key.clone(), vec![root], None, false, false, now);
            let _ = app.drain_requests();
            app.update(Msg::Key(key_event(KeyCode::Char('T'), KeyModifiers::SHIFT)), now);
            let asks = app.drain_requests();
            let ask = asks
                .iter()
                .find(|ask| matches!(ask.request, Request::StartThread { .. }))
                .expect("StartThread asked");
            let Request::StartThread { conversation, message, .. } = &ask.request else {
                unreachable!();
            };
            assert_eq!(conversation, &key);
            assert_eq!(message.as_deref(), Some("r1"));
            assert!(app.thread.is_none());
            let created = Key::new(&key.account(), "th-discord");
            app.on_answer(
                ask.tag.clone(),
                Ok(Response::Conversation {
                    conversation: Conversation::new(
                        created.clone(),
                        ConversationKind::Thread,
                        "General",
                    ),
                }),
                now,
            );
            assert_eq!(app.thread.as_ref().map(|t| t.pane.key.clone()), Some(created));
            app.thread.as_ref().unwrap().pane.root.as_ref().unwrap().thread.as_ref().unwrap().id.clone()
        };
        assert_eq!(done, "th-discord");

        // Discord direct with no direct threads: cannot start a new thread.
        let (mut app, now, _row, key) = thread_app(
            Network::Discord,
            ConversationKind::Direct,
            Capabilities { threads: true, ..Capabilities::default() },
        );
        let root = Message::plain("r1", "Ada", "start here", 10, false);
        app.apply_newest(key, vec![root], None, false, false, now);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Char('T'), KeyModifiers::SHIFT)), now);
        assert!(app.thread.is_none());
        assert!(app.notice.is_some());
        assert!(app.drain_requests().is_empty());

        // A reply (quote) is not a new thread root; an existing thread still opens.
        let (mut app, now, _row, key) = thread_app(
            Network::Slack,
            ConversationKind::Channel,
            Capabilities { threads: true, direct_threads: true, ..Capabilities::default() },
        );
        let mut reply = Message::plain("r1", "Ada", "reply", 10, false);
        reply.reply_to = Some(protocol::ReplyTo {
            id: "x".into(),
            sender: "Ada".into(),
            snippet: "parent".into(),
            person: None,
            deleted: false,
            thumb: None,
            story: false,
        });
        app.apply_newest(key, vec![reply], None, false, false, now);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Char('T'), KeyModifiers::SHIFT)), now);
        assert!(app.thread.is_none());

        let (mut app, now, _row, key) = thread_app(
            Network::Discord,
            ConversationKind::Direct,
            Capabilities::default(),
        );
        let mut root = Message::plain("r1", "Ada", "existing", 10, false);
        root.thread = Some(thread_summary("th-existing", 3));
        app.apply_newest(key, vec![root], None, false, false, now);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Char('T'), KeyModifiers::SHIFT)), now);
        assert_eq!(
            app.thread.as_ref().map(|t| t.pane.key.id.clone()),
            Some("th-existing".into())
        );
    }

    #[test]
    fn thread_and_conversation_sends_keep_their_keys_across_focus_and_switching() {
        let (mut app, now, row, parent_key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        // Parent draft.
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Paste("parent draft".into()), now);
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert_eq!(app.composer_draft(&parent_key).as_deref(), Some("parent draft"));
        let mut root = Message::plain("root", "Ada", "root", 10, false);
        root.thread = Some(thread_summary("th-1", 1));
        let reply = Message::plain("r1", "Bob", "reply", 11, false);
        let thread_key = open_thread_with(&mut app, root, vec![reply], now);
        let _ = app.drain_requests();

        // Focus the thread composer, paste (never sends) and Enter sends to the thread key.
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.key_context(), KeyContext::Composer);
        assert!(app.composer.is_focused_for(&thread_key));
        app.update(Msg::Paste("thread text".into()), now);
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. })));
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        let mut sent = app
            .drain_requests()
            .into_iter()
            .filter_map(|ask| match ask.request {
                Request::Send { conversation, text, client_id, .. } => {
                    Some((conversation, text, client_id))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, thread_key);
        assert_eq!(sent[0].1, "thread text");
        app.on_answer(
            Tag::Send { conversation: thread_key.clone(), client_id: sent[0].2.clone() },
            Ok(Response::Ok),
            now,
        );
        let _ = app.drain_requests();
        assert_eq!(app.composer_draft(&thread_key).as_deref(), Some(""));
        assert_eq!(app.composer_draft(&parent_key).as_deref(), Some("parent draft"));
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::SetDraft { .. })));

        // Ctrl+T switches to the parent composer; Enter sends the parent draft to the parent key.
        app.update(Msg::Key(key_event(KeyCode::Char('t'), KeyModifiers::CONTROL)), now);
        assert_eq!(app.key_context(), KeyContext::Composer);
        assert!(app.composer.is_focused_for(&parent_key));
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        sent = app
            .drain_requests()
            .into_iter()
            .filter_map(|ask| match ask.request {
                Request::Send { conversation, text, client_id, .. } => {
                    Some((conversation, text, client_id))
                }
                _ => None,
            })
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, parent_key);
        assert_eq!(sent[0].1, "parent draft");
        app.on_answer(
            Tag::Send { conversation: parent_key.clone(), client_id: sent[0].2.clone() },
            Ok(Response::Ok),
            now,
        );
        let _ = app.drain_requests();
        assert!(app.thread.is_some(), "thread stays open after switching focus");

        // Switching conversations with a thread open closes the thread and sends to the new key.
        app.update(Msg::Key(key_event(KeyCode::Char('t'), KeyModifiers::CONTROL)), now);
        assert!(app.composer.is_focused_for(&thread_key));
        app.update(Msg::Paste("thread only".into()), now);
        let beta_key = Key::new(&parent_key.account(), "C2");
        let beta = Conversation::new(beta_key.clone(), row.kind, "Beta");
        app.open_conversation(beta, now);
        assert!(app.thread.is_none());
        assert_eq!(app.focus_pane, FocusPane::Conversation);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Paste("to beta".into()), now);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        let sends: Vec<(Key, String)> = app
            .drain_requests()
            .into_iter()
            .filter_map(|ask| match ask.request {
                Request::Send { conversation, text, .. } => Some((conversation, text)),
                _ => None,
            })
            .collect();
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].0, beta_key);
        assert_eq!(sends[0].1, "to beta");
        assert_eq!(app.composer_draft(&thread_key).as_deref(), Some("thread only"));
    }

    #[test]
    fn thread_edit_delete_react_and_up_arrow_act_on_thread_messages() {
        let (mut app, now, _row, parent_key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let mut root = Message::plain("root", "Ada", "root text", 10, false);
        root.thread = Some(thread_summary("th-1", 2));
        let mine = Message::plain("r1", "Me", "mine in thread", 11, true);
        let mine2 = Message::plain("r2", "Me", "newest in thread", 12, true);
        let thread_key = open_thread_with(&mut app, root, vec![mine, mine2.clone()], now);

        // Up in an empty thread composer edits my last sent thread message.
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Up, KeyModifiers::NONE)), now);
        assert_eq!(
            app.composer_draft(&thread_key).as_deref(),
            Some("newest in thread")
        );
        app.update(Msg::Key(key_event(KeyCode::End, KeyModifiers::CONTROL)), now);
        app.update(Msg::Key(key_event(KeyCode::Char('!'), KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        let edits: Vec<(Key, String)> = app
            .drain_requests()
            .into_iter()
            .filter_map(|ask| match ask.request {
                Request::Edit { conversation, message_id, .. } => Some((conversation, message_id)),
                _ => None,
            })
            .collect();
        assert_eq!(edits, vec![(thread_key.clone(), "r2".to_owned())]);
        app.on_answer(
            Tag::Edit { conversation: thread_key.clone(), message_id: "r2".into() },
            Ok(Response::Ok),
            now,
        );
        let _ = app.drain_requests();
        // Leave the composer focus back to the thread pane.
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(app.thread.is_some());

        // Select the own thread message; react, edit and delete all target the thread key.
        app.update(Msg::Key(key_event(KeyCode::Char('['), KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Char('['), KeyModifiers::NONE)), now);
        assert_eq!(app.picker.selected_message_id(&thread_key), Some("r1"));
        app.update(Msg::Key(key_event(KeyCode::Char('+'), KeyModifiers::SHIFT)), now);
        assert!(app.picker.is_open());
        for c in "thumbsup".chars() {
            app.update(Msg::Key(key_event(KeyCode::Char(c), KeyModifiers::NONE)), now);
        }
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        let reacts: Vec<Key> = app
            .drain_requests()
            .into_iter()
            .filter_map(|ask| match ask.request {
                Request::React { conversation, message_id, .. } if message_id == "r1" => {
                    Some(conversation)
                }
                _ => None,
            })
            .collect();
        assert_eq!(reacts, vec![thread_key.clone()]);

        app.update(Msg::Key(key_event(KeyCode::Char('x'), KeyModifiers::NONE)), now);
        assert!(app.composer.has_confirm());
        app.update(Msg::Key(key_event(KeyCode::Char('y'), KeyModifiers::NONE)), now);
        let deletes: Vec<(Key, String)> = app
            .drain_requests()
            .into_iter()
            .filter_map(|ask| match ask.request {
                Request::Delete { conversation, message_id, .. } => {
                    Some((conversation, message_id))
                }
                _ => None,
            })
            .collect();
        assert_eq!(deletes, vec![(thread_key.clone(), "r1".to_owned())]);
        assert_eq!(app.picker.selected_message_id(&parent_key), None);
    }

    #[test]
    fn thread_paging_and_live_updates_use_the_thread_key_and_keep_the_root() {
        let (mut app, now, _row, parent_key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let mut root = Message::plain("root", "Ada", "root text", 1, false);
        root.thread = Some(thread_summary("th-1", 40));
        app.apply_newest(parent_key.clone(), vec![root.clone()], None, false, false, now);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Char('T'), KeyModifiers::SHIFT)), now);
        let thread_key = app.thread.as_ref().unwrap().pane.key.clone();
        let _ = app.drain_requests();
        let replies: Vec<Message> = (0..40)
            .map(|n| Message::plain(format!("r{n}"), "Ada", format!("line {n}"), 100 + n, false))
            .collect();
        app.on_answer(
            Tag::MessagesNewest { key: thread_key.clone() },
            Ok(Response::Messages {
                conversation: thread_key.clone(),
                messages: replies,
                last_read: None,
                older: true,
                newer: false,
            }),
            now,
        );
        let _ = app.drain_requests();
        // Ignore any immediate older prefetch from being at the top; scroll to top forces one.
        app.thread.as_mut().unwrap().pane.loading_older = false;
        app.thread.as_mut().unwrap().pane.older = true;
        app.scroll_pane_top(FocusPane::Thread, now);
        let asks = app.drain_requests();
        assert!(
            asks.iter().any(|ask| matches!(
                &ask.request,
                Request::Messages { conversation, page: Page::Before { id }, .. }
                    if conversation == &thread_key && id == "r0"
            )),
            "thread pages older replies with the thread key"
        );
        app.thread.as_mut().unwrap().pane.loading_older = false;

        // A live change for the thread requests the thread newest page, not the parent's.
        let _ = app.drain_requests();
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![Change::Messages { conversation: thread_key.clone() }],
            },
            now,
        );
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(&ask.tag, Tag::MessagesNewest { key } if *key == thread_key))
            .expect("thread live refresh");
        let mut newer = app.thread.as_ref().unwrap().pane.messages.clone();
        newer.push(Message::plain("r40", "Ada", "live reply", 200, false));
        app.on_answer(
            ask.tag.clone(),
            Ok(Response::Messages {
                conversation: thread_key.clone(),
                messages: newer,
                last_read: None,
                older: true,
                newer: false,
            }),
            now,
        );
        assert_eq!(
            app.thread.as_ref().unwrap().pane.messages.last().map(|m| m.id.as_str()),
            Some("r40")
        );
        assert!(app.thread.as_ref().unwrap().pane.root.is_some());
        assert!(app
            .thread
            .as_ref()
            .unwrap()
            .pane
            .messages
            .iter()
            .all(|message| message.id != "root"));

        // A parent refresh updates the thread's root snapshot.
        let _ = app.drain_requests();
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![Change::Messages { conversation: parent_key.clone() }],
            },
            now,
        );
        let asks = app.drain_requests();
        let parent_ask = asks
            .iter()
            .find(|ask| matches!(&ask.tag, Tag::MessagesNewest { key } if *key == parent_key))
            .expect("parent live refresh");
        let mut edited_root = root;
        edited_root.text = "root edited".into();
        app.on_answer(
            parent_ask.tag.clone(),
            Ok(Response::Messages {
                conversation: parent_key,
                messages: vec![edited_root],
                last_read: None,
                older: false,
                newer: false,
            }),
            now,
        );
        assert_eq!(
            app.thread.as_ref().unwrap().pane.root.as_ref().unwrap().text,
            "root edited"
        );
    }

    #[test]
    fn thread_mark_read_only_for_the_focused_visible_pane() {
        let (mut app, now, _row, parent_key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let mut root = Message::plain("root", "Ada", "root text", 10, false);
        root.thread = Some(thread_summary("th-1", 1));
        let reply = Message::plain("r1", "Bob", "reply", 11, false);
        let thread_key = open_thread_with(&mut app, root, vec![reply], now);
        let asks = app.drain_requests();
        assert!(
            asks.iter().any(|ask| matches!(
                &ask.tag,
                Tag::MarkRead { key, message_id } if *key == thread_key && message_id == "r1"
            )),
            "thread focused marks its visible reply read"
        );
        assert!(
            asks.iter().all(|ask| !matches!(
                &ask.tag,
                Tag::MarkRead { key, .. } if *key == parent_key
            )),
            "parent is not marked read while the thread has focus"
        );
        app.on_answer(
            Tag::MarkRead { key: thread_key.clone(), message_id: "r1".into() },
            Ok(Response::Ok),
            now,
        );
        let _ = app.drain_requests();
        app.read.last_sent.clear();

        // Switching to the parent composer marks the parent's visible message, not the thread.
        app.update(Msg::Key(key_event(KeyCode::Char('t'), KeyModifiers::CONTROL)), now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.tag,
            Tag::MarkRead { key, message_id } if *key == parent_key && message_id == "root"
        )));
        assert!(asks.iter().all(|ask| !matches!(
            &ask.tag,
            Tag::MarkRead { key, .. } if *key == thread_key
        )));
        app.on_answer(
            Tag::MarkRead { key: parent_key.clone(), message_id: "root".into() },
            Ok(Response::Ok),
            now,
        );
        let _ = app.drain_requests();

        // A new thread reply arriving while the parent has focus is not marked read.
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![Change::Messages { conversation: thread_key.clone() }],
            },
            now,
        );
        let _ = app.drain_requests();
        app.on_answer(
            Tag::MessagesNewest { key: thread_key.clone() },
            Ok(Response::Messages {
                conversation: thread_key.clone(),
                messages: vec![
                    Message::plain("r1", "Bob", "reply", 11, false),
                    Message::plain("r2", "Bob", "unseen", 12, false),
                ],
                last_read: None,
                older: false,
                newer: false,
            }),
            now,
        );
        let asks = app.drain_requests();
        assert!(asks.iter().all(|ask| !matches!(
            &ask.tag,
            Tag::MarkRead { key, .. } if *key == thread_key
        )));
        assert!(asks.iter().all(|ask| !matches!(
            &ask.tag,
            Tag::MarkRead { message_id, .. } if message_id == "r2"
        )));

        // With the terminal unfocused, neither pane is marked read.
        app.update(Msg::Focus(false), now);
        let _ = app.drain_requests();
        app.maybe_mark_read(now);
        assert!(app.drain_requests().is_empty());
    }

    #[test]
    fn thread_esc_closes_after_composer_steps_and_mouse_focus_switches() {
        let (mut app, now, _row, parent_key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let mut root = Message::plain("root", "Ada", "root text", 10, false);
        root.thread = Some(thread_summary("th-1", 1));
        let reply = Message::plain("r1", "Bob", "reply", 11, false);
        let thread_key = open_thread_with(&mut app, root, vec![reply], now);
        let _ = app.drain_requests();

        // Click the thread composer focuses it, paste never sends.
        let panes = ui::panes_for(&app);
        let tc = panes.thread_composer;
        app.update(click_msg(tc.x + 2, tc.y + 2), now);
        assert_eq!(app.key_context(), KeyContext::Composer);
        assert!(app.composer.is_focused_for(&thread_key));
        app.update(Msg::Paste("thread draft".into()), now);
        assert!(!app.composer.is_focused_for(&parent_key));
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. })));

        // First Esc leaves the thread composer; the thread stays open with its draft.
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(app.thread.is_some());
        assert_eq!(app.key_context(), KeyContext::Conversation);
        assert_eq!(app.composer_draft(&thread_key).as_deref(), Some("thread draft"));

        // Clicking the main composer switches focus back to the parent box.
        let mc = panes.composer;
        app.update(click_msg(mc.x + 2, mc.y + 2), now);
        assert_eq!(app.key_context(), KeyContext::Composer);
        assert!(app.composer.is_focused_for(&parent_key));

        // Second Esc from the thread pane closes the thread; clicking thread again reopens draft.
        let tm = panes.thread_messages;
        app.update(click_msg(tm.x + 2, tm.bottom() - 2), now);
        assert_eq!(app.key_context(), KeyContext::Conversation);
        assert!(app.thread.is_some());
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(app.thread.is_none());
        assert_eq!(app.focus_pane, FocusPane::Conversation);
    }

    #[test]
    fn mouse_wheel_over_thread_scrolls_thread_without_moving_focus_or_draft() {
        let (mut app, now, _row, parent_key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let mut root = Message::plain("root", "Ada", "root text", 1, false);
        root.thread = Some(thread_summary("th-1", 40));
        let replies: Vec<Message> = (0..40)
            .map(|n| Message::plain(format!("r{n}"), "Ada", format!("line {n}"), 10 + n, false))
            .collect();
        let _thread_key = open_thread_with(&mut app, root, replies, now);
        let _ = app.drain_requests();
        // Focus the main composer with a draft.
        app.set_focus_pane(FocusPane::Conversation, now);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(app.key_context(), KeyContext::Composer);
        app.update(Msg::Paste("main draft".into()), now);
        let panes = ui::panes_for(&app);
        let col = panes.thread_messages.x + 3;
        let row = panes.thread_messages.y + 3;
        let _ = app.drain_requests();
        app.update(wheel_msg(col, row, false), now);
        assert!(app.thread.as_ref().unwrap().pane.offset_from_bottom > 0);
        assert_eq!(app.key_context(), KeyContext::Composer);
        assert!(app.composer.is_focused_for(&parent_key));
        assert_eq!(app.composer_draft(&parent_key).as_deref(), Some("main draft"));
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. })));
        let before = app.thread.as_ref().unwrap().pane.offset_from_bottom;
        app.update(wheel_msg(col, row, true), now);
        assert!(app.thread.as_ref().unwrap().pane.offset_from_bottom < before);
        assert_eq!(app.key_context(), KeyContext::Composer);
    }

    #[test]
    fn thread_pane_resizes_by_drag_saves_its_width_and_replaces_in_a_narrow_terminal() {
        let (mut app, now, _row, _key) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let mut root = Message::plain("root", "Ada", "root text", 1, false);
        root.thread = Some(thread_summary("th-1", 1));
        let _ = open_thread_with(&mut app, root, vec![Message::plain("r1", "Bob", "reply", 2, false)], now);
        let _ = app.drain_requests();
        let panes = ui::panes_for(&app);
        assert!(!panes.thread_replaces);
        assert!(panes.messages.width >= crate::columns::MESSAGES_MIN);
        assert_eq!(panes.thread.width, crate::columns::THREAD_DEFAULT);
        let border = panes.thread_messages.x;
        let row = 4;
        assert!(!app.update(click_msg(border, row), now));
        assert!(app.update(drag_msg(border - 5, row), now));
        let resized = ui::panes_for(&app);
        assert_eq!(resized.thread.width, crate::columns::THREAD_DEFAULT + 5);
        assert!(resized.messages.width >= crate::columns::MESSAGES_MIN);
        assert!(!app.update(up_msg(border - 5, row), now));
        let saved = app.take_save_columns().expect("thread width saved");
        assert_eq!(saved.thread, crate::columns::THREAD_DEFAULT + 5);

        // Narrow terminal: the thread takes the conversation pane's place.
        app.update(Msg::Resize(70, 30), now);
        assert_eq!(app.focus_pane, FocusPane::Thread);
        let narrow = ui::panes_for(&app);
        assert!(narrow.thread_replaces, "thread replaces conversation at 70 columns");
        assert_eq!(narrow.messages.width, 0);
        assert_eq!(narrow.composer.width, 0);
        assert_eq!(narrow.thread_messages.width, narrow.thread.width);
        assert!(narrow.thread_messages.width >= crate::columns::MESSAGES_MIN);
        let screen = screen_of(&app, 70, 30);
        assert!(screen.contains("root text"), "{screen}");
        assert!(screen.contains("reply"), "{screen}");
        assert!(screen.contains("Thread composer"), "{screen}");
    }


    struct RecordingLauncher {
        calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl open::Launcher for RecordingLauncher {
        fn open(&mut self, argument: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push(argument.to_owned());
            Ok(())
        }
    }

    fn record_launcher(app: &mut App) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        app.set_launcher(Box::new(RecordingLauncher { calls: calls.clone() }));
        calls
    }

    fn recorded(calls: &std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> Vec<String> {
        calls.lock().unwrap().clone()
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinyclient-tui-app-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn source_file(dir: &std::path::Path, name: &str, bytes: &[u8]) -> String {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn linked_message(text: &str, part: &str, url: &str) -> Message {
        let mut message = Message::plain("m1", "Ada", text, 10, false);
        let start = text.find(part).unwrap();
        message.spans = vec![protocol::Span {
            start: start as u32,
            end: (start + part.len()) as u32,
            style: protocol::Style::Link { url: url.into() },
        }];
        message
    }

    fn file_with_path(id: &str, kind: protocol::MediaKind, path: &str) -> MediaFile {
        let mut file = MediaFile::new(id, kind);
        file.path = Some(path.to_owned());
        file
    }

    fn screen_of_app(app: &App) -> String {
        screen_of(app, app.width, app.height)
    }

    fn link_cell(app: &App) -> (u16, u16) {
        let panes = ui::panes_for(app);
        let inner = ui::inner(panes.messages);
        let pane = app.open.as_ref().unwrap();
        let opts = messages::LayoutOptions {
            show_spoilers: app.show_spoilers,
            media: Some(&app.media),
            account: Some(pane.key.account()),
        };
        let laid = messages::layout_pane_with(pane, usize::from(inner.width), unix_now(), &opts);
        let height = usize::from(inner.height);
        let total = laid.lines.len();
        let offset = pane.offset_from_bottom.min(total.saturating_sub(height));
        let end = total.saturating_sub(offset);
        let start = end.saturating_sub(height);
        let line_index = (start..end)
            .find(|line| laid.line_links.get(*line).is_some_and(|links| !links.is_empty()))
            .expect("a link line on screen");
        let link = &laid.line_links[line_index][0];
        (
            inner.x + link.start as u16,
            inner.y + (line_index - start) as u16,
        )
    }

    fn attachment_cell(app: &App, attachment_index: usize) -> (u16, u16) {
        let panes = ui::panes_for(app);
        let inner = ui::inner(panes.messages);
        let pane = app.open.as_ref().unwrap();
        let opts = messages::LayoutOptions {
            show_spoilers: app.show_spoilers,
            media: Some(&app.media),
            account: Some(pane.key.account()),
        };
        let laid = messages::layout_pane_with(pane, usize::from(inner.width), unix_now(), &opts);
        let height = usize::from(inner.height);
        let total = laid.lines.len();
        let offset = pane.offset_from_bottom.min(total.saturating_sub(height));
        let end = total.saturating_sub(offset);
        let start = end.saturating_sub(height);
        let line_index = (start..end)
            .find(|line| {
                laid.line_attachments.get(*line).copied().flatten() == Some(attachment_index)
            })
            .expect("an attachment line on screen");
        (inner.x + 2, inner.y + (line_index - start) as u16)
    }

    #[test]
    fn o_opens_a_single_link_and_a_thread_uses_its_own_selected_message() {
        let now = Instant::now();
        let (mut app, key, _) = mouse_app(vec![linked_message(
            "read https://example.com/a now",
            "https://example.com/a",
            "https://example.com/a",
        )]);
        let calls = record_launcher(&mut app);
        assert!(recorded(&calls).is_empty(), "nothing opens on its own");
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert_eq!(recorded(&calls), vec!["https://example.com/a".to_owned()]);
        assert_eq!(app.status_note.as_deref(), Some("Opened https://example.com/a"));
        assert!(!key.id.is_empty());

        // Thread pane: `o` opens the thread's selected message, not the parent's.
        let (mut app, now, _row, _parent) =
            thread_app(Network::Slack, ConversationKind::Channel, Capabilities::default());
        let calls = record_launcher(&mut app);
        let mut root = Message::plain("root", "Ada", "parent https://parent.example/x", 1, false);
        root.spans = vec![protocol::Span {
            start: 7,
            end: 32,
            style: protocol::Style::Link { url: "https://parent.example/x".into() },
        }];
        root.thread = Some(thread_summary("th-1", 1));
        let reply = linked_message("reply https://thread.example/y", "https://thread.example/y", "https://thread.example/y");
        let mut reply = reply;
        reply.id = "r1".into();
        let _thread_key = open_thread_with(&mut app, root, vec![reply], now);
        let _ = app.drain_requests();
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert_eq!(recorded(&calls), vec!["https://thread.example/y".to_owned()]);
    }

    #[test]
    fn a_masked_link_or_several_targets_opens_the_chooser_before_opening() {
        let now = Instant::now();
        let masked = linked_message("[docs](https://evil.example/y)", "docs", "https://evil.example/y");
        let (mut app, _key, _) = mouse_app(vec![masked]);
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert!(recorded(&calls).is_empty(), "a masked link needs the chooser");
        assert!(app.open_chooser.is_some());
        let screen = screen_of_app(&app);
        assert!(screen.contains("https://evil.example/y"), "{screen}");
        assert!(screen.contains("docs"), "{screen}");
        // Escape cancels without opening.
        app.update(Msg::Key(key_event(KeyCode::Esc, KeyModifiers::NONE)), now);
        assert!(app.open_chooser.is_none());
        assert!(recorded(&calls).is_empty());
        // The key then Enter opens the confirmed destination.
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(recorded(&calls), vec!["https://evil.example/y".to_owned()]);
        assert!(app.open_chooser.is_none());

        // Two links show both real destinations and open the one chosen.
        let first = linked_message(
            "one https://a.example/x two https://b.example/y",
            "https://a.example/x",
            "https://a.example/x",
        );
        let mut two = first;
        two.spans.push(protocol::Span {
            start: 30,
            end: 47,
            style: protocol::Style::Link { url: "https://b.example/y".into() },
        });
        let (mut app, _key, _) = mouse_app(vec![two]);
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert!(recorded(&calls).is_empty());
        let screen = screen_of_app(&app);
        assert!(screen.contains("https://a.example/x"), "{screen}");
        assert!(screen.contains("https://b.example/y"), "{screen}");
        app.update(Msg::Key(key_event(KeyCode::Down, KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(recorded(&calls), vec!["https://b.example/y".to_owned()]);
    }

    #[test]
    fn clicking_a_link_or_a_file_row_opens_that_one() {
        let now = Instant::now();
        let dir = scratch_dir("click");
        let open_dir = dir.join("opened");
        let (mut app, _key, _) = mouse_app(vec![linked_message(
            "read https://example.com/a now",
            "https://example.com/a",
            "https://example.com/a",
        )]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        let (col, row) = link_cell(&app);
        app.update(click_msg(col, row), now);
        assert_eq!(recorded(&calls), vec!["https://example.com/a".to_owned()]);

        let source = source_file(&dir, "cache-report", b"report bytes");
        let mut message = Message::plain("m1", "Ada", "file attached", 10, false);
        let mut file = file_with_path("f1", protocol::MediaKind::File, &source);
        file.bytes = 12;
        message.attachments = vec![protocol::Attachment::new("report.pdf", file)];
        let (mut app, _key, _) = mouse_app(vec![message]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        let (col, row) = attachment_cell(&app, 0);
        app.update(click_msg(col, row), now);
        let calls = recorded(&calls);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].starts_with('/'), "{calls:?}");
        assert!(calls[0].ends_with("/report.pdf"), "{calls:?}");
        assert!(std::path::Path::new(&calls[0]).is_file());
        assert_eq!(std::fs::read(&calls[0]).unwrap(), b"report bytes");
        assert_eq!(app.status_note.as_deref(), Some("Opened report.pdf"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clicking_or_opening_a_masked_link_shows_the_real_destination_before_opening() {
        let now = Instant::now();
        let masked = linked_message("[docs](https://evil.example/y)", "docs", "https://evil.example/y");
        let (mut app, _key, _) = mouse_app(vec![masked]);
        let calls = record_launcher(&mut app);
        let (col, row) = link_cell(&app);
        app.update(click_msg(col, row), now);
        assert!(recorded(&calls).is_empty(), "masked click goes through the chooser");
        assert!(app.open_chooser.is_some());
        assert!(screen_of_app(&app).contains("https://evil.example/y"));
        app.update(Msg::Key(key_event(KeyCode::Enter, KeyModifiers::NONE)), now);
        assert_eq!(recorded(&calls), vec!["https://evil.example/y".to_owned()]);
    }

    #[test]
    fn dangerous_unknown_and_option_like_files_are_guarded() {
        let now = Instant::now();
        let dir = scratch_dir("guards");
        let open_dir = dir.join("opened");
        let source = source_file(&dir, "cache", b"data");

        for (name, words) in [
            ("setup.command", "can run code"),
            ("installer.pkg", "can run code"),
            ("shortcut.webloc", "can run code"),
            ("mystery.xyz", "not a known safe file type"),
            ("noextension", "not a known safe file type"),
        ] {
            let mut message = Message::plain("m1", "Ada", "attached", 10, false);
            let file = file_with_path("f1", protocol::MediaKind::File, &source);
            message.attachments = vec![protocol::Attachment::new(name, file)];
            let (mut app, _key, _) = mouse_app(vec![message]);
            app.set_open_dir(open_dir.clone());
            let calls = record_launcher(&mut app);
            app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
            assert!(recorded(&calls).is_empty(), "{name}");
            assert!(
                app.notice.as_deref().is_some_and(|notice| notice.contains(words)),
                "{name}: {:?}",
                app.notice
            );
            assert!(app.drain_requests().is_empty(), "{name} should not fetch");
        }

        // An option-like file name still goes to /usr/bin/open as an absolute path.
        let mut message = Message::plain("m1", "Ada", "attached", 10, false);
        let file = file_with_path("f1", protocol::MediaKind::File, &source);
        message.attachments = vec![protocol::Attachment::new("-rf.pdf", file)];
        let (mut app, _key, _) = mouse_app(vec![message]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        let calls = recorded(&calls);
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with('/'), "{calls:?}");
        assert!(!calls[0].starts_with('-'), "{calls:?}");
        assert!(calls[0].ends_with("/-rf.pdf"), "{calls:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn audio_and_video_attachments_and_calls_are_not_opened() {
        let now = Instant::now();
        let mut message = Message::plain("m1", "Ada", "voice and clip", 10, false);
        message.attachments = vec![
            protocol::Attachment::new("voice.ogg", MediaFile::new("a", protocol::MediaKind::Audio)),
            protocol::Attachment::new("clip.mp4", MediaFile::new("v", protocol::MediaKind::Video)),
        ];
        let (mut app, _key, _) = mouse_app(vec![message]);
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert!(recorded(&calls).is_empty());
        assert_eq!(app.notice.as_deref(), Some("Audio and video are not opened here."));
        assert!(app.drain_requests().is_empty());

        let mut call = Message::plain("m2", "Ada", "call https://meeting.example/x", 11, false);
        call.kind = protocol::MessageKind::System;
        call.call = Some(protocol::CallNote {
            outcome: protocol::CallOutcome::Ended,
            caller_id: String::new(),
            seconds: Some(12),
            participants: Vec::new(),
            video: true,
            call_id: None,
        });
        call.spans = vec![protocol::Span {
            start: 5,
            end: 30,
            style: protocol::Style::Link { url: "https://meeting.example/x".into() },
        }];
        let (mut app, _key, _) = mouse_app(vec![call]);
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert!(recorded(&calls).is_empty());
        assert_eq!(app.notice.as_deref(), Some("Calls are not opened here."));
    }

    #[test]
    fn spoilers_are_not_opened_until_revealed_and_bad_schemes_are_refused() {
        let now = Instant::now();
        let text = "secret https://secret.example/x";
        let mut message = Message::plain("m1", "Ada", text, 10, false);
        let start = text.find("https://secret.example/x").unwrap() as u32;
        let end = start + "https://secret.example/x".len() as u32;
        message.spans = vec![
            protocol::Span {
                start,
                end,
                style: protocol::Style::Link { url: "https://secret.example/x".into() },
            },
            protocol::Span { start, end, style: protocol::Style::Spoiler },
        ];
        let (mut app, _key, _) = mouse_app(vec![message]);
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert!(recorded(&calls).is_empty());
        assert_eq!(app.notice.as_deref(), Some("Reveal the spoiler before opening it."));
        app.update(Msg::Key(key_event(KeyCode::Char('s'), KeyModifiers::NONE)), now);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert_eq!(recorded(&calls), vec!["https://secret.example/x".to_owned()]);

        let bad = linked_message("bad file:///etc/passwd here", "file:///etc/passwd", "file:///etc/passwd");
        let (mut app, _key, _) = mouse_app(vec![bad]);
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert!(recorded(&calls).is_empty());
        assert_eq!(app.notice.as_deref(), Some("This message has no link or file to open."));
        let (col, row) = link_cell(&app);
        app.update(click_msg(col, row), now);
        assert!(recorded(&calls).is_empty());
        assert!(app.notice.as_deref().is_some_and(|words| words.contains("Only http")));
    }

    #[test]
    fn files_not_on_disk_are_fetched_first_then_opened_and_failures_are_shown() {
        let now = Instant::now();
        let dir = scratch_dir("fetch");
        let open_dir = dir.join("opened");
        let source = source_file(&dir, "cache-report", b"fetched report");

        let mut message = Message::plain("m1", "Ada", "attached", 10, false);
        message.attachments = vec![protocol::Attachment::new(
            "report.pdf",
            MediaFile::new("f1", protocol::MediaKind::File),
        )];
        let (mut app, _key, _) = mouse_app(vec![message]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert!(recorded(&calls).is_empty());
        assert_eq!(app.status_note.as_deref(), Some("Fetching report.pdf…"));
        let asks = app.drain_requests();
        let fetch = asks
            .iter()
            .find(|ask| matches!(&ask.tag, Tag::Fetch { ids, .. } if ids == &vec!["f1".to_owned()]))
            .expect("Fetch asked");
        assert!(matches!(
            &fetch.request,
            Request::Fetch { ids, size: None, .. } if ids == &vec!["f1".to_owned()]
        ));
        let tag = fetch.tag.clone();
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(Response::Media {
                    files: vec![file_with_path("f1", protocol::MediaKind::File, &source)],
                })),
            },
            now,
        );
        let calls = recorded(&calls);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].starts_with('/') && calls[0].ends_with("/report.pdf"), "{calls:?}");
        assert_eq!(std::fs::read(&calls[0]).unwrap(), b"fetched report");
        assert_eq!(app.status_note.as_deref(), Some("Fetched and opened report.pdf"));

        // A failed fetch shows the reason and never opens.
        let mut message = Message::plain("m1", "Ada", "attached", 10, false);
        message.attachments = vec![protocol::Attachment::new(
            "broken.pdf",
            MediaFile::new("f2", protocol::MediaKind::File),
        )];
        let (mut app, key, _) = mouse_app(vec![message]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        let asks = app.drain_requests();
        let fetch = asks
            .iter()
            .find(|ask| matches!(&ask.tag, Tag::Fetch { .. }))
            .expect("Fetch asked");
        let tag = fetch.tag.clone();
        let account = key.account();
        let mut failed = MediaFile::new("f2", protocol::MediaKind::File);
        failed.failed = Some("No permission".into());
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(Response::Media { files: vec![failed] })),
            },
            now,
        );
        assert!(recorded(&calls).is_empty());
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.contains("Couldn't fetch broken.pdf") && notice.contains("No permission")),
            "{:?}",
            app.notice
        );
        assert_eq!(account.network, key.network);

        // A fetch error answer is reported too.
        let mut message = Message::plain("m1", "Ada", "attached", 10, false);
        message.attachments = vec![protocol::Attachment::new(
            "offline.pdf",
            MediaFile::new("f3", protocol::MediaKind::File),
        )];
        let (mut app, _key, _) = mouse_app(vec![message]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        let asks = app.drain_requests();
        let fetch = asks
            .iter()
            .find(|ask| matches!(&ask.tag, Tag::Fetch { .. }))
            .expect("Fetch asked");
        let tag = fetch.tag.clone();
        app.update(
            Msg::Answer {
                tag,
                result: Err(ClientError::Slow),
            },
            now,
        );
        assert!(recorded(&calls).is_empty());
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|notice| notice.contains("Couldn't fetch offline.pdf")),
            "{:?}",
            app.notice
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_fetched_file_that_changes_on_disk_opens_when_the_change_lands() {
        let now = Instant::now();
        let dir = scratch_dir("change");
        let open_dir = dir.join("opened");
        let source = source_file(&dir, "cache", b"late bytes");
        let mut message = Message::plain("m1", "Ada", "attached", 10, false);
        message.attachments = vec![protocol::Attachment::new(
            "late.pdf",
            MediaFile::new("f1", protocol::MediaKind::File),
        )];
        let (mut app, key, _) = mouse_app(vec![message]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        let asks = app.drain_requests();
        let fetch = asks
            .iter()
            .find(|ask| matches!(&ask.tag, Tag::Fetch { .. }))
            .expect("Fetch asked");
        let tag = fetch.tag.clone();
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(Response::Media {
                    files: vec![MediaFile::new("f1", protocol::MediaKind::File)],
                })),
            },
            now,
        );
        assert!(recorded(&calls).is_empty(), "still waiting for the path");
        let account = key.account();
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![protocol::Change::Media {
                    account,
                    file: file_with_path("f1", protocol::MediaKind::File, &source),
                }],
            },
            now,
        );
        let calls = recorded(&calls);
        assert_eq!(calls.len(), 1);
        assert!(calls[0].ends_with("/late.pdf"), "{calls:?}");
        assert_eq!(std::fs::read(&calls[0]).unwrap(), b"late bytes");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clicking_a_chooser_row_opens_it_and_chooser_blocks_other_pane_clicks() {
        let now = Instant::now();
        let dir = scratch_dir("chooser-click");
        let open_dir = dir.join("opened");
        let source = source_file(&dir, "cache", b"file");
        let mut message = linked_message(
            "see https://a.example/x",
            "https://a.example/x",
            "https://a.example/x",
        );
        let file = file_with_path("f1", protocol::MediaKind::File, &source);
        message.attachments = vec![protocol::Attachment::new("report.pdf", file)];
        let (mut app, _key, _) = mouse_app(vec![message]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        app.update(Msg::Key(key_event(KeyCode::Char('o'), KeyModifiers::NONE)), now);
        assert!(app.open_chooser.is_some());
        let chooser = app.open_chooser.as_ref().unwrap();
        let geo = ui::open::geometry(app.width, app.height, chooser.items.len()).unwrap();
        app.update(click_msg(geo.list.x + 2, geo.list.y + 1), now);
        let calls = recorded(&calls);
        assert_eq!(calls.len(), 1);
        assert!(calls[0].ends_with("/report.pdf"), "{calls:?}");
        assert!(app.open_chooser.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clicking_an_image_box_opens_its_original_file() {
        let now = Instant::now();
        let dir = scratch_dir("image-click");
        let open_dir = dir.join("opened");
        let source = source_file(&dir, "cache-image", b"\x89PNG\r\n\x1a\n");
        let mut message = Message::plain("m1", "Ada", "a picture", 10, false);
        let mut file = file_with_path("img1", protocol::MediaKind::Image, &source);
        file.width = 400;
        file.height = 200;
        message.attachments = vec![protocol::Attachment::new("sunset.jpg", file)];
        let (mut app, _key, _) = mouse_app(vec![message]);
        app.set_open_dir(open_dir.clone());
        let calls = record_launcher(&mut app);
        let panes = ui::panes_for(&app);
        let inner = ui::inner(panes.messages);
        let pane = app.open.as_ref().unwrap();
        let opts = messages::LayoutOptions {
            show_spoilers: false,
            media: Some(&app.media),
            account: Some(pane.key.account()),
        };
        let laid = messages::layout_pane_with(pane, usize::from(inner.width), unix_now(), &opts);
        let height = usize::from(inner.height);
        let total = laid.lines.len();
        let offset = pane.offset_from_bottom.min(total.saturating_sub(height));
        let end = total.saturating_sub(offset);
        let start = end.saturating_sub(height);
        let box_top = laid.boxes[0].top;
        let row_index = box_top.min(end.saturating_sub(1)).max(start);
        let (col, row) = (inner.x + 2, inner.y + (row_index - start) as u16);
        app.update(click_msg(col, row), now);
        let calls = recorded(&calls);
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].ends_with("/sunset.jpg"), "{calls:?}");
        assert_eq!(app.status_note.as_deref(), Some("Opened sunset.jpg"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
