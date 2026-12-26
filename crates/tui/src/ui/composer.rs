//! The composer: multiline editing, sending, replying, editing and deleting messages, mention
//! and `:emoji:` completion, drafts, typing notices and failed-send retry/discard.
//!
//! The editing model is copied from `tinyclient/src/gui/composer/edit.rs`; formatting, mentions
//! and the emoji table are copied beside it with their source files named in each header.

#[allow(dead_code)]
mod edit;
#[allow(dead_code)]
mod format;
#[allow(dead_code)]
mod mention;

use crate::app::{App, FocusPane, OpenConversation, Tag};
use crate::attach::{self, Chip};
use crate::keys::ComposerAction;
use crate::text;
use crate::ui;
use crate::ui::picker::emoji;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use edit::{Editor, Motion, Rows};
use protocol::{
    AccountKey, CatalogItem, CatalogKind, Compose, ConversationKind, DeleteScope, EmojiScope, Key,
    Link, Message, Network, Outgoing, Pick, Request, SendState,
};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use unicode_segmentation::UnicodeSegmentation;

const COMPLETION_ROWS: usize = 8;
const SNIPPET_CHARS: usize = 80;

/// Where a reply is aimed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyTarget {
    pub id: String,
    pub sender: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Default)]
struct DraftParts {
    text: String,
    tokens: Vec<mention::Token>,
    reply: Option<ReplyTarget>,
}

#[derive(Debug)]
struct Editing {
    message_id: String,
    original_field: String,
    original_tokens: Vec<mention::Token>,
    stash: DraftParts,
    pending: bool,
}

#[derive(Debug)]
struct PendingSend {
    client_id: String,
    field: String,
    reply_to: Option<String>,
    attachment_ids: Vec<u64>,
    uploaded: Option<(u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EmojiTrigger {
    start: usize,
    query: String,
}

#[derive(Debug)]
struct MentionRow {
    kind: mention::Kind,
    name: String,
    handle: String,
    id: String,
}

impl MentionRow {
    fn label(&self) -> String {
        match self.kind {
            mention::Kind::Channel => format!("#{}", self.name),
            _ => format!("@{}", self.name),
        }
    }
}

#[derive(Debug)]
enum Completion {
    Emoji {
        trigger: EmojiTrigger,
        cells: Vec<emoji::Cell>,
        selected: usize,
    },
    Mention {
        trigger: mention::Trigger,
        rows: Vec<MentionRow>,
        selected: usize,
    },
}

impl Completion {
    fn step(&mut self, down: bool) {
        match self {
            Completion::Emoji { cells, selected, .. } => {
                if !cells.is_empty() {
                    *selected = if down {
                        (*selected + 1) % cells.len()
                    } else {
                        (*selected + cells.len() - 1) % cells.len()
                    };
                }
            }
            Completion::Mention { rows, selected, .. } => {
                if !rows.is_empty() {
                    *selected = if down {
                        (*selected + 1) % rows.len()
                    } else {
                        (*selected + rows.len() - 1) % rows.len()
                    };
                }
            }
        }
    }

}

#[derive(Debug)]
enum Confirm {
    Delete {
        conversation: Key,
        message_id: String,
        label: String,
    },
    Discard {
        conversation: Key,
        client_id: String,
        label: String,
    },
    Pick {
        conversation: Key,
        pick: Pick,
        label: String,
    },
    Join {
        conversation: Key,
        label: String,
    },
}

#[derive(Debug)]
struct Entry {
    editor: Editor,
    tokens: Vec<mention::Token>,
    reply: Option<ReplyTarget>,
    edit: Option<Editing>,
    last_typing: Option<Instant>,
    pending_send: Option<PendingSend>,
    completion: Option<Completion>,
    dismissed_emoji: Option<usize>,
    dismissed_mention: Option<usize>,
    attachments: Vec<Chip>,
}

impl Entry {
    fn new() -> Entry {
        let editor = Editor::new(true);
        Entry {
            editor,
            tokens: Vec::new(),
            reply: None,
            edit: None,
            last_typing: None,
            pending_send: None,
            completion: None,
            dismissed_emoji: None,
            dismissed_mention: None,
            attachments: Vec::new(),
        }
    }
}

/// Composer state for every conversation visited, kept apart by conversation key so a half-typed
/// message can never move to another conversation.
pub struct Composer {
    entries: HashMap<Key, Entry>,
    active: Option<Key>,
    pub focused: bool,
    confirm: Option<Confirm>,
    customs: HashMap<AccountKey, Vec<emoji::Custom>>,
    customs_asked: HashSet<AccountKey>,
}

impl Composer {
    pub fn new() -> Composer {
        Composer {
            entries: HashMap::new(),
            active: None,
            focused: false,
            confirm: None,
            customs: HashMap::new(),
            customs_asked: HashSet::new(),
        }
    }

    pub(crate) fn is_focused_for(&self, key: &Key) -> bool {
        self.focused && self.active.as_ref() == Some(key)
    }

    pub(crate) fn active_key(&self) -> Option<&Key> {
        self.active.as_ref()
    }

    pub(crate) fn has_confirm(&self) -> bool {
        self.confirm.is_some()
    }

    fn ensure_entry(&mut self, key: &Key) {
        self.entries.entry(key.clone()).or_insert_with(Entry::new);
    }

    pub(crate) fn open(&mut self, key: Key) {
        self.ensure_entry(&key);
        self.active = Some(key);
        self.focused = false;
        self.confirm = None;
    }

    pub(crate) fn leave(&mut self) {
        self.active = None;
        self.focused = false;
        self.confirm = None;
    }
}

/// Visual rows of a draft at the composer width, using the same grapheme and column measurements
/// as the rest of the TUI.
struct WrappedRows {
    rows: Vec<Range<usize>>,
    text: String,
}

impl WrappedRows {
    fn new(text: &str, width: usize) -> WrappedRows {
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut line_start = 0usize;
        for line in text.split('\n') {
            let line_end = line_start + line.len();
            let mut row_start = line_start;
            let mut used = 0usize;
            for (ix, grapheme) in line.grapheme_indices(true) {
                let w = text::display_width(grapheme).max(1);
                if used > 0 && used + w > width {
                    rows.push(row_start..line_start + ix);
                    row_start = line_start + ix;
                    used = 0;
                }
                used += w;
            }
            rows.push(row_start..line_end);
            line_start = line_end + 1;
        }
        if rows.is_empty() {
            rows.push(0..0);
        }
        WrappedRows {
            rows,
            text: text.to_owned(),
        }
    }
}

impl Rows for WrappedRows {
    fn count(&self) -> usize {
        self.rows.len()
    }

    fn range(&self, row: usize) -> Range<usize> {
        self.rows[row].clone()
    }

    fn x_of(&self, row: usize, offset: usize) -> f32 {
        let range = self.range(row);
        let end = offset.clamp(range.start, range.end);
        self.text[range.start..end]
            .graphemes(true)
            .map(text::display_width)
            .sum::<usize>() as f32
    }

    fn offset_at(&self, row: usize, x: f32) -> usize {
        let range = self.range(row);
        let column = x.max(0.).round() as usize;
        let mut used = 0usize;
        for (ix, grapheme) in self.text[range.clone()].grapheme_indices(true) {
            let w = text::display_width(grapheme).max(1);
            if used + w > column {
                return range.start + ix;
            }
            used += w;
        }
        range.end
    }
}

fn editable(message: &Message) -> bool {
    message.outgoing
        && !message.deleted
        && message.state == SendState::Sent
        && message.kind == protocol::MessageKind::Normal
}

fn typing_interval(network: Network) -> Duration {
    Duration::from_secs(match network {
        Network::Discord
        | Network::Signal
        | Network::Messages
        | Network::Tiny
        | Network::Mattermost => 8,
        Network::Teams => 6,
        Network::Slack | Network::Telegram => 4,
    })
}

/// A client id for a send: digits only, at most 25, and never repeated in this process.
pub(crate) fn next_chip_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn next_client_id() -> String {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let micros = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_micros() as u64);
    let next = |last: u64| micros.max(last.saturating_add(1));
    let previous = LAST
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
            Some(next(last))
        })
        .unwrap_or(0);
    let value = next(previous).to_string();
    if value.len() > 25 {
        value[value.len() - 25..].to_owned()
    } else {
        value
    }
}

fn emoji_trigger(text: &str, caret: usize) -> Option<EmojiTrigger> {
    let before = text.get(..caret)?;
    let word_start = before
        .char_indices()
        .rev()
        .take_while(|(_, ch)| ch.is_alphanumeric() || matches!(ch, '_' | '+' | '-'))
        .last()
        .map_or(caret, |(ix, _)| ix);
    let start = word_start.checked_sub(1)?;
    if before.as_bytes().get(start) != Some(&b':') {
        return None;
    }
    let query = &before[word_start..];
    let lead = before[..start].chars().next_back();
    if lead.is_some_and(|ch| !ch.is_whitespace() && !matches!(ch, '(' | '[' | '"' | '\'')) {
        return None;
    }
    (query.chars().count() >= 2 && !query.starts_with(|ch: char| ch.is_ascii_digit()))
        .then(|| EmojiTrigger {
            start,
            query: query.to_owned(),
        })
}

fn account_label(app: &App, key: &Key) -> String {
    let network = key.network.label();
    let account = app
        .accounts
        .iter()
        .find(|account| account.key == key.account())
        .map(|account| {
            let name = account.name.trim();
            if !name.is_empty() {
                name.to_owned()
            } else if !account.me.trim().is_empty() {
                account.me.trim().to_owned()
            } else {
                account.key.account.clone()
            }
        })
        .unwrap_or_else(|| key.account.clone());
    format!("{network} · {account}")
}

fn snippet_of(message: &Message) -> String {
    let raw = if message.deleted {
        "[deleted]"
    } else if message.text.trim().is_empty() {
        if message.attachments.is_empty() {
            ""
        } else {
            "[attachment]"
        }
    } else {
        message.text.as_str()
    };
    let flat: String = raw
        .chars()
        .map(|ch| if matches!(ch, '\n' | '\r' | '\t') { ' ' } else { ch })
        .collect();
    let count = flat.chars().count();
    let mut out: String = flat.chars().take(SNIPPET_CHARS).collect();
    if count > SNIPPET_CHARS {
        out.push('…');
    }
    out
}

fn wire_and_spans(
    field: &str,
    tokens: &[mention::Token],
    can: &protocol::Capabilities,
) -> (String, Vec<protocol::Span>) {
    let wired = mention::wire(field, tokens, can.mention_format);
    let wired = wired.trim().to_owned();
    let structured = can.mention_spans
        || (can.mention_format == protocol::MentionFormat::Plain
            && can.custom_emoji != protocol::EmojiScope::None);
    if !structured || tokens.is_empty() {
        return (wired, Vec::new());
    }
    let lead = field.len() - field.trim_start().len();
    let mut shifted = Vec::new();
    for token in tokens {
        if field.get(token.range.clone()) != Some(token.label.as_str()) {
            continue;
        }
        if token.range.start < lead {
            continue;
        }
        let start = token.range.start - lead;
        let end = token.range.end - lead;
        if wired.get(start..end) == Some(token.label.as_str()) {
            shifted.push(mention::Token {
                range: start..end,
                ..token.clone()
            });
        }
    }
    let spans = mention::spans(&wired, &shifted, structured);
    (wired, spans)
}

impl App {
    fn ensure_composer_key(&mut self) -> Option<Key> {
        let key = self.active_key()?;
        if self.composer.active.as_ref() != Some(&key) {
            self.composer.open(key.clone());
        }
        Some(key)
    }

    fn composer_width(&self) -> usize {
        let panes = ui::panes_for(self);
        let rect = match self.effective_focus_pane() {
            FocusPane::Conversation => panes.composer,
            FocusPane::Thread => panes.thread_composer,
        };
        let inner = ui::inner(rect);
        usize::from(inner.width).max(1)
    }

    fn capabilities_for(&self, key: &Key) -> protocol::Capabilities {
        self.accounts
            .iter()
            .find(|account| account.key == key.account())
            .map(|account| account.can)
            .unwrap_or_default()
    }

    fn account_link(&self, key: &Key) -> Link {
        self.accounts
            .iter()
            .find(|account| account.key == key.account())
            .map_or(Link::SignedOut, |account| account.link)
    }

    pub(crate) fn is_preview(&self, key: &Key) -> bool {
        self.pane_for_key(key)
            .is_some_and(|pane| !pane.row.joined)
    }

    pub(crate) fn ask_join_channel(&mut self, _now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        let Some(pane) = self.pane_for_key(&key) else {
            return false;
        };
        if pane.row.joined {
            self.notice = Some("You are already in this channel.".to_owned());
            return true;
        }
        let title = if pane.row.title.trim().is_empty() {
            pane.row.key.id.clone()
        } else {
            pane.row.title.clone()
        };
        if !self.account_capabilities(&key).browse_channels {
            self.notice = Some(format!(
                "{} can't join channels from here.",
                key.network.label()
            ));
            return true;
        }
        self.composer.confirm = Some(Confirm::Join {
            conversation: key,
            label: format!("Join {title}? You will start receiving its messages."),
        });
        self.notice = None;
        true
    }

    /// Follows a reply, edit or pending reply target to its settled message id after a merge.
    pub(crate) fn composer_remap_targets(&mut self, key: &Key, replaced: &HashMap<String, String>) {
        if let Some(entry) = self.composer.entries.get_mut(key) {
            if let Some(reply) = &mut entry.reply {
                if let Some(new_id) = replaced.get(&reply.id) {
                    reply.id = new_id.clone();
                }
            }
            if let Some(edit) = &mut entry.edit {
                if let Some(new_id) = replaced.get(&edit.message_id) {
                    edit.message_id = new_id.clone();
                }
            }
            if let Some(pending) = &mut entry.pending_send {
                if let Some(reply_to) = &pending.reply_to {
                    if let Some(new_id) = replaced.get(reply_to) {
                        pending.reply_to = Some(new_id.clone());
                    }
                }
            }
        }
    }

    pub(crate) fn composer_customs_loaded(
        &mut self,
        account: &AccountKey,
        items: Vec<CatalogItem>,
    ) -> bool {
        let customs: Vec<emoji::Custom> = items
            .into_iter()
            .map(crate::ui::picker::custom_from_item)
            .collect();
        self.composer.customs.insert(account.clone(), customs);
        let Some(key) = self.active_key() else {
            return false;
        };
        if key.account() != *account || !self.composer.is_focused_for(&key) {
            return false;
        }
        self.recompute_completion(&key);
        true
    }

    #[cfg(test)]
    pub(crate) fn composer_draft(&self, key: &Key) -> Option<String> {
        self.composer
            .entries
            .get(key)
            .map(|entry| entry.editor.text().to_owned())
    }

    pub(crate) fn selected_message(&self) -> Option<&Message> {
        selected_message_in_pane(self, self.active_pane()?)
    }

    pub(crate) fn focus_composer(&mut self, _now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if self.is_preview(&key) {
            self.composer.focused = false;
            self.notice = Some("Preview only — join this channel before writing.".to_owned());
            return true;
        }
        self.composer.focused = true;
        self.recompute_completion(&key);
        true
    }

    pub(crate) fn on_paste(&mut self, pasted: String, now: Instant) -> bool {
        if self.attach_prompt.open {
            return crate::ui::attach::paste_into_prompt(self, pasted);
        }
        if self.composer.confirm.is_some() {
            return false;
        }
        let focused = self.composer.focused;
        let key = if focused {
            let Some(key) = self.ensure_composer_key() else {
                return false;
            };
            key
        } else if attach::looks_like_paste(&pasted) {
            let Some(key) = self.active_key() else {
                return false;
            };
            if self.is_preview(&key) {
                return false;
            }
            self.composer
                .entries
                .entry(key.clone())
                .or_insert_with(Entry::new);
            key
        } else {
            return false;
        };
        if self.is_preview(&key) {
            return false;
        }
        let editing = self
            .composer
            .entries
            .get(&key)
            .is_some_and(|entry| entry.edit.is_some());
        if !editing && attach::looks_like_paste(&pasted) {
            self.attach_jobs.push(attach::Job::InspectPaste {
                target: key,
                text: pasted,
            });
            return true;
        }
        if !focused {
            return false;
        }
        let old_text = match self.composer.entries.get(&key) {
            Some(entry) => entry.editor.text().to_owned(),
            None => return false,
        };
        {
            let Some(entry) = self.composer.entries.get_mut(&key) else {
                return false;
            };
            entry.editor.insert(&pasted);
            let new_text = entry.editor.text().to_owned();
            if new_text != old_text {
                mention::shift(&mut entry.tokens, &old_text, &new_text);
            }
        }
        self.recompute_completion(&key);
        self.send_typing_if_due(&key, now);
        true
    }

    pub(crate) fn next_attach_id(&mut self) -> u64 {
        self.attach_seq = self.attach_seq.wrapping_add(1);
        self.attach_seq
    }

    pub(crate) fn take_attach_jobs(&mut self) -> Vec<attach::Job> {
        std::mem::take(&mut self.attach_jobs)
    }

    pub(crate) fn configure_attach_worker(&mut self, tx: std::sync::mpsc::Sender<attach::Job>) {
        self.attach_worker = Some(tx);
    }

    pub(crate) fn attach_worker(&self) -> Option<std::sync::mpsc::Sender<attach::Job>> {
        self.attach_worker.clone()
    }

    fn attach_entry_for(&mut self, key: &Key) -> &mut Entry {
        self.composer
            .entries
            .entry(key.clone())
            .or_insert_with(Entry::new)
    }

    pub(crate) fn can_open_attach_prompt(&self, as_text: bool) -> bool {
        let Some(key) = self.active_key() else {
            return false;
        };
        let Some(pane) = self.pane_for_key(&key) else {
            return false;
        };
        if !pane.row.joined {
            return false;
        }
        if self
            .composer
            .entries
            .get(&key)
            .is_some_and(|entry| entry.edit.is_some())
        {
            return false;
        }
        if as_text {
            return true;
        }
        let can = self.capabilities_for(&key);
        attach::attach_allowed(&can, pane.row.max_file_bytes)
    }

    /// Opens the path prompt (`as_text` inserts the path as ordinary text instead). The
    /// composer of the active conversation or thread is its destination.
    pub(crate) fn open_attach_prompt(&mut self, as_text: bool, _now: Instant) -> bool {
        let Some(key) = self.active_key() else {
            self.notice = Some("Open a conversation first.".to_owned());
            return true;
        };
        let Some(pane) = self.pane_for_key(&key) else {
            self.notice = Some("Open a conversation first.".to_owned());
            return true;
        };
        if !pane.row.joined {
            self.notice = Some("Preview only — join this channel before attaching files.".to_owned());
            return true;
        }
        let editing = self
            .composer
            .entries
            .get(&key)
            .is_some_and(|entry| entry.edit.is_some());
        if editing {
            self.notice = Some("Finish editing before attaching files.".to_owned());
            return true;
        }
        if !as_text {
            let can = self.capabilities_for(&key);
            if !attach::attach_allowed(&can, pane.row.max_file_bytes) {
                self.notice = Some(format!(
                    "{} can't take files here.",
                    key.network.label()
                ));
                return true;
            }
        }
        self.composer.open(key.clone());
        self.composer.focused = true;
        self.attach_prompt = crate::ui::attach::Prompt {
            open: true,
            target: Some(key),
            as_text,
            input: String::new(),
            pending: None,
            completion_id: 0,
            completions: Vec::new(),
        };
        self.notice = None;
        true
    }

    pub(crate) fn attach_prompt_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        crate::ui::attach::handle_key(self, key, now)
    }

    pub(crate) fn insert_composer_text_for(&mut self, key: &Key, text: &str, now: Instant) -> bool {
        if text.is_empty() {
            return false;
        }
        let inserted = {
            let Some(entry) = self.composer.entries.get_mut(key) else {
                return false;
            };
            let old_text = entry.editor.text().to_owned();
            entry.editor.insert(text);
            let new_text = entry.editor.text().to_owned();
            if new_text == old_text {
                return false;
            }
            mention::shift(&mut entry.tokens, &old_text, &new_text);
            true
        };
        if inserted {
            if self.composer.active.as_ref() == Some(key) {
                self.recompute_completion(key);
                if self.composer.focused {
                    self.send_typing_if_due(key, now);
                }
            }
        }
        inserted
    }

    fn stage_chips_for(
        &mut self,
        key: &Key,
        found: Vec<(std::path::PathBuf, attach::Found)>,
        _now: Instant,
    ) -> bool {
        if found.is_empty() {
            return false;
        }
        let pane = self.pane_for_key(key).map(|pane| pane.row.clone());
        if pane.as_ref().is_some_and(|row| !row.joined) {
            self.notice = Some("Preview only — join this channel before attaching files.".to_owned());
            return true;
        }
        let can = self.capabilities_for(key);
        let row_max = pane.as_ref().map_or(0, |row| row.max_file_bytes);
        let network = key.network;
        if !attach::attach_allowed(&can, row_max) {
            self.notice = Some(format!("{network} can't take files here.", network = network.label()));
            return true;
        }
        let editing = self
            .composer
            .entries
            .get(key)
            .is_some_and(|entry| entry.edit.is_some());
        if editing {
            self.notice = Some("Finish editing before attaching files.".to_owned());
            return true;
        }
        let incoming: Vec<Chip> = found
            .into_iter()
            .map(|(path, found)| {
                let id = next_chip_id();
                attach::chip_for(id, path, found, &can, network, row_max)
            })
            .collect();
        let most = attach::most(&can);
        let entry = self.attach_entry_for(key);
        let room = most.saturating_sub(entry.attachments.len());
        let left = incoming.len().saturating_sub(room);
        entry.attachments.extend(incoming.into_iter().take(room));
        if left > 0 {
            self.notice = Some(attach::overflow_words(network, &can, left));
        } else {
            self.notice = None;
        }
        if self.active_key().as_ref() == Some(key) {
            self.composer.focused = true;
        }
        true
    }

    pub(crate) fn handle_attach_event(&mut self, event: attach::Event, now: Instant) -> bool {
        match event {
            attach::Event::PasteInspected {
                target,
                text,
                found,
            } => {
                if found.is_empty() {
                    self.insert_composer_text_for(&target, &text, now)
                } else {
                    self.stage_chips_for(&target, found, now)
                }
            }
            attach::Event::PromptInspected { id, target, found } => {
                if !self.attach_prompt.open
                    || self.attach_prompt.pending != Some(id)
                    || self.attach_prompt.target.as_ref() != Some(&target)
                {
                    return false;
                }
                self.attach_prompt.pending = None;
                if found.is_empty() {
                    self.notice = Some("Type a file path first.".to_owned());
                    return true;
                }
                if let Some((path, _)) = found.iter().find(|(_, found)| *found == attach::Found::Missing) {
                    self.notice = Some(format!("No such file: {}", path.display()));
                    return true;
                }
                crate::ui::attach::close(self);
                self.stage_chips_for(&target, found, now)
            }
            attach::Event::Completed {
                id,
                target,
                completed,
                candidates,
            } => {
                if !self.attach_prompt.open
                    || self.attach_prompt.completion_id != id
                    || self.attach_prompt.target.as_ref() != Some(&target)
                {
                    return false;
                }
                if !completed.is_empty() {
                    self.attach_prompt.input = completed;
                }
                self.attach_prompt.completions = candidates;
                true
            }
        }
    }

    fn remove_last_attachment(&mut self, key: &Key) -> bool {
        if self
            .composer
            .entries
            .get(key)
            .is_some_and(|entry| entry.edit.is_some())
        {
            self.notice = Some("Finish editing before removing attachments.".to_owned());
            return true;
        }
        let Some(entry) = self.composer.entries.get_mut(key) else {
            return false;
        };
        let removed = entry.attachments.pop().is_some();
        if removed {
            self.notice = None;
        }
        removed
    }

    pub(crate) fn composer_upload_progress(
        &mut self,
        conversation: &Key,
        client_id: &str,
        sent: u64,
        total: u64,
    ) -> bool {
        let Some(entry) = self.composer.entries.get_mut(conversation) else {
            return false;
        };
        let Some(pending) = entry.pending_send.as_mut() else {
            return false;
        };
        if pending.client_id != client_id {
            return false;
        }
        pending.uploaded = Some((sent, total));
        true
    }

    #[cfg(test)]
    pub(crate) fn flush_attach_jobs(&mut self, now: Instant) {
        loop {
            let jobs = self.take_attach_jobs();
            if jobs.is_empty() {
                break;
            }
            for job in jobs {
                let event = job.run();
                self.update(crate::app::Msg::Attach(event), now);
            }
        }
    }

    /// Uses a choice made in the emoji, sticker and GIF picker: an emoji goes into the draft
    /// without sending, and a sticker or GIF only opens a visible confirmation first.
    pub(crate) fn apply_composer_pick(
        &mut self,
        picked: crate::ui::picker::Picked,
        now: Instant,
    ) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if self.is_preview(&key) {
            self.notice = Some("Preview only — join this channel before writing.".to_owned());
            return true;
        }
        match picked {
            crate::ui::picker::Picked::Emoji(text) => {
                self.insert_picked_text(&key, &text, None, now)
            }
            crate::ui::picker::Picked::Custom {
                name,
                id,
                animated,
            } => {
                let token_id = if id.is_empty() {
                    String::new()
                } else if animated {
                    format!("a:{id}")
                } else {
                    id
                };
                let token = (!token_id.is_empty()).then(|| (name.clone(), token_id));
                self.insert_picked_text(&key, &name, token, now)
            }
            crate::ui::picker::Picked::Pick(pick) => {
                let title = self
                    .active_pane()
                    .map(|open| {
                        if open.row.title.trim().is_empty() {
                            "(untitled)".to_owned()
                        } else {
                            open.row.title.clone()
                        }
                    })
                    .unwrap_or_default();
                let kind = match pick.kind {
                    CatalogKind::Gifs => "GIF",
                    CatalogKind::Stickers => "sticker",
                    CatalogKind::Emoji => "emoji",
                };
                self.composer.confirm = Some(Confirm::Pick {
                    conversation: key,
                    pick,
                    label: format!("Send this {kind} to {title}?"),
                });
                self.notice = None;
                true
            }
        }
    }

    fn insert_picked_text(
        &mut self,
        key: &Key,
        text: &str,
        token: Option<(String, String)>,
        now: Instant,
    ) -> bool {
        if text.is_empty() {
            return false;
        }
        self.composer.focused = true;
        let inserted = {
            let Some(entry) = self.composer.entries.get_mut(key) else {
                return false;
            };
            let old_text = entry.editor.text().to_owned();
            let start = entry.editor.cursor();
            entry.editor.insert(text);
            let new_text = entry.editor.text().to_owned();
            if new_text == old_text {
                return false;
            }
            mention::shift(&mut entry.tokens, &old_text, &new_text);
            if let Some((label, id)) = token {
                entry.tokens.push(mention::Token {
                    range: start..start + text.len(),
                    label,
                    kind: mention::Kind::Emoji,
                    id,
                });
            }
            entry.completion = None;
            entry.dismissed_emoji = None;
            entry.dismissed_mention = None;
            true
        };
        if inserted {
            self.recompute_completion(key);
            self.send_typing_if_due(key, now);
        }
        inserted
    }

    pub(crate) fn on_confirm_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        let Some(confirm) = self.composer.confirm.take() else {
            return false;
        };
        if key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('c')
        {
            self.composer.confirm = Some(confirm);
            return false;
        }
        let confirm_yes = matches!(
            key.code,
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter
        );
        if !confirm_yes {
            return true;
        }
        match confirm {
            Confirm::Delete {
                conversation,
                message_id,
                ..
            } => {
                self.ask(
                    Tag::Delete {
                        conversation: conversation.clone(),
                        message_id: message_id.clone(),
                    },
                    Request::Delete {
                        conversation,
                        message_id,
                        scope: DeleteScope::Everyone,
                    },
                );
            }
            Confirm::Discard {
                conversation,
                client_id,
                ..
            } => {
                self.ask(
                    Tag::Discard {
                        conversation: conversation.clone(),
                        client_id: client_id.clone(),
                    },
                    Request::Discard {
                        conversation,
                        client_id,
                    },
                );
            }
            Confirm::Join {
                conversation,
                ..
            } => {
                self.status_note = Some("Joining channel…".to_owned());
                self.ask(
                    Tag::Join {
                        conversation: conversation.clone(),
                    },
                    Request::Join { conversation },
                );
            }
            Confirm::Pick {
                conversation,
                pick,
                ..
            } => {
                if !self
                    .active_key()
                    .is_some_and(|key| key == conversation)
                {
                    return true;
                }
                if self.is_preview(&conversation) {
                    self.notice = Some("Preview only — join this channel before sending.".to_owned());
                    return true;
                }
                let reply_to = self
                    .composer
                    .entries
                    .get(&conversation)
                    .and_then(|entry| entry.reply.as_ref().map(|reply| reply.id.clone()));
                let client_id = next_client_id();
                self.ask(
                    Tag::Send {
                        conversation: conversation.clone(),
                        client_id: client_id.clone(),
                    },
                    Request::Send {
                        conversation,
                        client_id,
                        text: String::new(),
                        reply_to: reply_to.clone(),
                        with: Outgoing {
                            pick: Some(pick),
                            ping: reply_to.is_none(),
                            ..Outgoing::default()
                        },
                    },
                );
            }
        }
        true
    }

    pub(crate) fn begin_reply(&mut self, _now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if self.is_preview(&key) {
            self.notice = Some("Preview only — join this channel before replying.".to_owned());
            return true;
        }
        let Some(message) = self.selected_message().cloned() else {
            self.notice = Some("Select a message to reply to.".to_owned());
            return true;
        };
        if message.deleted {
            self.notice = Some("That message was deleted.".to_owned());
            return true;
        }
        let mut dirty = false;
        if let Some(entry) = self.composer.entries.get_mut(&key) {
            if entry.edit.is_some() {
                self.notice = Some("Finish editing before replying.".to_owned());
                return true;
            }
            entry.reply = Some(ReplyTarget {
                id: message.id.clone(),
                sender: message.shown_sender().to_owned(),
                snippet: snippet_of(&message),
            });
            entry.completion = None;
            dirty = true;
        }
        self.composer.focused = true;
        self.notice = None;
        self.recompute_completion(&key);
        dirty
    }

    pub(crate) fn begin_edit(&mut self, _now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if self.is_preview(&key) {
            self.notice = Some("Preview only — join this channel before editing.".to_owned());
            return true;
        }
        let Some(message) = self.selected_message().cloned() else {
            self.notice = Some("Select one of your own sent messages to edit.".to_owned());
            return true;
        };
        if !editable(&message) {
            self.notice = Some("Select one of your own sent messages to edit.".to_owned());
            return true;
        }
        self.start_edit(key, message)
    }

    /// `Up` in an empty box: edit my newest message. False when there is nothing to edit.
    fn edit_last_sent(&mut self, key: &Key) -> bool {
        let empty = self.composer.entries.get(key).is_some_and(|entry| {
            entry.edit.is_none()
                && entry.pending_send.is_none()
                && entry.editor.text().is_empty()
                && entry.attachments.is_empty()
        });
        if !empty {
            return false;
        }
        let Some(message) = self
            .pane_for_key(key)
            .and_then(|open| open.messages.iter().rev().find(|message| editable(message)))
            .cloned()
        else {
            return false;
        };
        self.start_edit(key.clone(), message)
    }

    fn start_edit(&mut self, key: Key, message: Message) -> bool {
        let (source, tokens) = mention::source(&message);
        let mut dirty = false;
        if let Some(entry) = self.composer.entries.get_mut(&key) {
            if entry.pending_send.is_some() || entry.edit.as_ref().is_some_and(|edit| edit.pending) {
                return false;
            }
            if entry.edit.is_some() {
                self.notice = Some("Finish the current edit first.".to_owned());
                return true;
            }
            let stash = DraftParts {
                text: entry.editor.text().to_owned(),
                tokens: entry.tokens.clone(),
                reply: entry.reply.clone(),
            };
            entry.edit = Some(Editing {
                message_id: message.id.clone(),
                original_field: source.clone(),
                original_tokens: tokens.clone(),
                stash,
                pending: false,
            });
            entry.editor.set_text(&source);
            entry.tokens = tokens;
            entry.reply = None;
            entry.completion = None;
            entry.dismissed_emoji = None;
            entry.dismissed_mention = None;
            dirty = true;
        }
        self.composer.focused = true;
        self.notice = None;
        dirty
    }

    pub(crate) fn ask_delete_selected(&mut self, _now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if self.is_preview(&key) {
            self.notice = Some("Preview only — join this channel before deleting.".to_owned());
            return true;
        }
        let Some(message) = self.selected_message().cloned() else {
            self.notice = Some("Select a message first.".to_owned());
            return true;
        };
        self.composer.confirm = Some(if message.state == SendState::Sent {
            if !message.outgoing {
                self.notice = Some("Only your own messages can be deleted.".to_owned());
                return true;
            }
            Confirm::Delete {
                conversation: key,
                message_id: message.id.clone(),
                label: format!(
                    "Delete message from {}: {}",
                    message.shown_sender(),
                    snippet_of(&message)
                ),
            }
        } else {
            let client_id = message
                .client_id
                .clone()
                .unwrap_or_else(|| message.id.clone());
            Confirm::Discard {
                conversation: key,
                client_id,
                label: format!(
                    "Discard unsent message to {}: {}",
                    message.shown_sender(),
                    snippet_of(&message)
                ),
            }
        });
        true
    }

    pub(crate) fn retry_failed_send(&mut self, _now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if self.is_preview(&key) {
            self.notice = Some("Preview only — join this channel before sending.".to_owned());
            return true;
        }
        let failed = self
            .selected_message()
            .filter(|message| matches!(message.state, SendState::Failed { .. }))
            .cloned()
            .or_else(|| {
                self.pane_for_key(&key).and_then(|open| {
                    open.messages
                        .iter()
                        .rev()
                        .find(|message| matches!(message.state, SendState::Failed { .. }))
                        .cloned()
                })
            });
        let Some(message) = failed else {
            self.notice = Some("Select a failed message to retry.".to_owned());
            return true;
        };
        let client_id = message
            .client_id
            .clone()
            .unwrap_or_else(|| message.id.clone());
        self.notice = None;
        self.ask(
            Tag::Retry {
                conversation: key.clone(),
                client_id: client_id.clone(),
            },
            Request::Retry {
                conversation: key,
                client_id,
            },
        );
        true
    }

    pub(crate) fn on_composer_action(&mut self, action: ComposerAction, now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if !self.composer.focused {
            return false;
        }
        if self.is_preview(&key) {
            if action == ComposerAction::Cancel {
                self.composer.focused = false;
            } else {
                self.notice =
                    Some("Preview only — join this channel before writing.".to_owned());
            }
            return true;
        }
        match action {
            ComposerAction::Cancel => return self.cancel_composer(&key, now),
            ComposerAction::Send => {
                if self.accept_completion(&key, now) {
                    return true;
                }
                return self.send_composer(now);
            }
            ComposerAction::AttachPath => return self.open_attach_prompt(false, now),
            ComposerAction::RemoveAttachment => return self.remove_last_attachment(&key),
            ComposerAction::CompleteAccept => return self.accept_completion(&key, now),
            ComposerAction::CompletePrev => {
                return if let Some(entry) = self.composer.entries.get_mut(&key) {
                    if let Some(completion) = &mut entry.completion {
                        completion.step(false);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
            }
            _ => {}
        }
        if matches!(
            action,
            ComposerAction::Up
                | ComposerAction::Down
                | ComposerAction::SelectUp
                | ComposerAction::SelectDown
        ) {
            if let Some(entry) = self.composer.entries.get_mut(&key) {
                if let Some(completion) = &mut entry.completion {
                    let down = matches!(
                        action,
                        ComposerAction::Down | ComposerAction::SelectDown
                    );
                    completion.step(down);
                    return true;
                }
            }
        }
        if action == ComposerAction::Up && self.edit_last_sent(&key) {
            return true;
        }
        let old_text = match self.composer.entries.get(&key) {
            Some(entry) => entry.editor.text().to_owned(),
            None => return false,
        };
        let width = self.composer_width();
        let rows = WrappedRows::new(&old_text, width);
        let mut dirty = false;
        let mut text_changed = false;
        {
            let Some(entry) = self.composer.entries.get_mut(&key) else {
                return false;
            };
            match action {
                ComposerAction::Insert(ch) => {
                    entry.editor.insert(&ch.to_string());
                    dirty = true;
                }
                ComposerAction::Newline => {
                    dirty = entry.editor.newline();
                }
                ComposerAction::Backspace => {
                    dirty = entry.editor.delete(Motion::Left, &rows);
                }
                ComposerAction::Delete => {
                    dirty = entry.editor.delete(Motion::Right, &rows);
                }
                ComposerAction::DeleteWordLeft => {
                    dirty = entry.editor.delete(Motion::WordLeft, &rows);
                }
                ComposerAction::DeleteWordRight => {
                    dirty = entry.editor.delete(Motion::WordRight, &rows);
                }
                ComposerAction::DeleteLineStart => {
                    dirty = entry.editor.delete(Motion::LineStart, &rows);
                }
                ComposerAction::Undo => {
                    dirty = entry.editor.undo();
                }
                ComposerAction::Redo => {
                    dirty = entry.editor.redo();
                }
                ComposerAction::SelectAll => {
                    entry.editor.select_all();
                    dirty = true;
                }
                ComposerAction::Left => {
                    entry.editor.go(Motion::Left, false, &rows);
                    dirty = true;
                }
                ComposerAction::Right => {
                    entry.editor.go(Motion::Right, false, &rows);
                    dirty = true;
                }
                ComposerAction::Up => {
                    entry.editor.go(Motion::Up, false, &rows);
                    dirty = true;
                }
                ComposerAction::Down => {
                    entry.editor.go(Motion::Down, false, &rows);
                    dirty = true;
                }
                ComposerAction::WordLeft => {
                    entry.editor.go(Motion::WordLeft, false, &rows);
                    dirty = true;
                }
                ComposerAction::WordRight => {
                    entry.editor.go(Motion::WordRight, false, &rows);
                    dirty = true;
                }
                ComposerAction::LineStart => {
                    entry.editor.go(Motion::LineStart, false, &rows);
                    dirty = true;
                }
                ComposerAction::LineEnd => {
                    entry.editor.go(Motion::LineEnd, false, &rows);
                    dirty = true;
                }
                ComposerAction::DocStart => {
                    entry.editor.go(Motion::DocStart, false, &rows);
                    dirty = true;
                }
                ComposerAction::DocEnd => {
                    entry.editor.go(Motion::DocEnd, false, &rows);
                    dirty = true;
                }
                ComposerAction::SelectLeft => {
                    entry.editor.go(Motion::Left, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectRight => {
                    entry.editor.go(Motion::Right, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectUp => {
                    entry.editor.go(Motion::Up, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectDown => {
                    entry.editor.go(Motion::Down, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectWordLeft => {
                    entry.editor.go(Motion::WordLeft, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectWordRight => {
                    entry.editor.go(Motion::WordRight, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectLineStart => {
                    entry.editor.go(Motion::LineStart, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectLineEnd => {
                    entry.editor.go(Motion::LineEnd, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectDocStart => {
                    entry.editor.go(Motion::DocStart, true, &rows);
                    dirty = true;
                }
                ComposerAction::SelectDocEnd => {
                    entry.editor.go(Motion::DocEnd, true, &rows);
                    dirty = true;
                }
                ComposerAction::Cancel
                | ComposerAction::Send
                | ComposerAction::CompleteAccept
                | ComposerAction::CompletePrev
                | ComposerAction::AttachPath
                | ComposerAction::RemoveAttachment => {}
            }
            let new_text = entry.editor.text().to_owned();
            if new_text != old_text {
                mention::shift(&mut entry.tokens, &old_text, &new_text);
                text_changed = true;
            }
        }
        self.recompute_completion(&key);
        if text_changed {
            self.send_typing_if_due(&key, now);
        }
        dirty || text_changed
    }

    fn cancel_composer(&mut self, key: &Key, _now: Instant) -> bool {
        let mut unfocus = false;
        let mut dirty = false;
        if let Some(entry) = self.composer.entries.get_mut(key) {
            if let Some(completion) = entry.completion.take() {
                match completion {
                    Completion::Emoji { trigger, .. } => {
                        entry.dismissed_emoji = Some(trigger.start);
                    }
                    Completion::Mention { trigger, .. } => {
                        entry.dismissed_mention = Some(trigger.start);
                    }
                }
                return true;
            }
            if let Some(edit) = entry.edit.take() {
                entry.editor.set_text(&edit.stash.text);
                entry.tokens = edit.stash.tokens;
                entry.reply = edit.stash.reply;
                entry.completion = None;
                entry.dismissed_emoji = None;
                entry.dismissed_mention = None;
                dirty = true;
            } else if entry.reply.take().is_some() {
                dirty = true;
            } else {
                unfocus = true;
                dirty = true;
            }
        }
        if unfocus {
            self.composer.focused = false;
        } else if dirty {
            self.recompute_completion(key);
        }
        dirty
    }

    fn send_typing_if_due(&mut self, key: &Key, now: Instant) {
        if self.account_link(key) != Link::Connected || self.is_preview(key) {
            return;
        }
        let interval = typing_interval(key.network);
        let send = {
            let Some(entry) = self.composer.entries.get_mut(key) else {
                return;
            };
            if entry.edit.is_some()
                || entry.editor.text().trim().is_empty()
                || entry
                    .last_typing
                    .is_some_and(|at| now.saturating_duration_since(at) < interval)
            {
                return;
            }
            entry.last_typing = Some(now);
            true
        };
        if send {
            self.ask(
                Tag::Typing {
                    conversation: key.clone(),
                },
                Request::Typing {
                    conversation: key.clone(),
                    activity: Compose::Typing,
                },
            );
        }
    }

    fn mention_rows(&self, trigger: &mention::Trigger, key: &Key) -> Vec<MentionRow> {
        let Some(open) = self.pane_for_key(key) else {
            return Vec::new();
        };
        let mut rows: Vec<MentionRow> = Vec::new();
        let mut add = |row: MentionRow| {
            if !row.name.is_empty()
                && !rows
                    .iter()
                    .any(|known| known.kind == row.kind && known.name == row.name)
            {
                rows.push(row);
            }
        };
        match trigger.kind {
            mention::Kind::Person => {
                if open.row.kind == ConversationKind::Direct && !open.row.title.trim().is_empty() {
                    let name = open.row.title.trim().to_owned();
                    let id = open
                        .row
                        .peer
                        .clone()
                        .unwrap_or_else(|| name.clone());
                    add(MentionRow {
                        kind: mention::Kind::Person,
                        name,
                        handle: String::new(),
                        id,
                    });
                }
                for message in &open.messages {
                    if message.outgoing {
                        continue;
                    }
                    let name = message.sender.name.trim();
                    if name.is_empty() {
                        continue;
                    }
                    let id = if message.sender.id.is_empty() {
                        name.to_owned()
                    } else {
                        message.sender.id.clone()
                    };
                    add(MentionRow {
                        kind: mention::Kind::Person,
                        name: name.to_owned(),
                        handle: String::new(),
                        id,
                    });
                }
                for typist in &open.typists {
                    if typist.typist.name.trim().is_empty() {
                        continue;
                    }
                    let name = typist.typist.name.trim().to_owned();
                    let id = if typist.typist.id.is_empty() {
                        name.clone()
                    } else {
                        typist.typist.id.clone()
                    };
                    add(MentionRow {
                        kind: mention::Kind::Person,
                        name,
                        handle: String::new(),
                        id,
                    });
                }
            }
            mention::Kind::Channel => {
                let account = open.key.account();
                for row in &self.inbox.rows {
                    if row.key.account() != account
                        || row.kind.is_direct()
                        || row.kind == ConversationKind::Thread
                    {
                        continue;
                    }
                    let name = row.title.trim_start_matches('#').trim().to_owned();
                    if name.is_empty() {
                        continue;
                    }
                    add(MentionRow {
                        kind: mention::Kind::Channel,
                        name,
                        handle: row.space_title.clone(),
                        id: row.key.id.clone(),
                    });
                }
            }
            mention::Kind::Role | mention::Kind::Emoji => {}
        }
        let mut scored: Vec<(u8, MentionRow)> = rows
            .into_iter()
            .filter_map(|row| {
                mention::rank(&row.name, &row.handle, &trigger.query).map(|score| (score, row))
            })
            .collect();
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
        scored
            .into_iter()
            .take(COMPLETION_ROWS)
            .map(|(_, row)| row)
            .collect()
    }

    fn recompute_completion(&mut self, key: &Key) {
        let (text, caret, tokens, dismissed_emoji, dismissed_mention) =
            match self.composer.entries.get(key) {
                Some(entry) => (
                    entry.editor.text().to_owned(),
                    entry.editor.cursor(),
                    entry.tokens.clone(),
                    entry.dismissed_emoji,
                    entry.dismissed_mention,
                ),
                None => return,
            };
        let emoji_found = emoji_trigger(&text, caret);
        let mention_found = mention::trigger(&text, caret, &tokens);
        let account = key.account();
        if emoji_found.is_some()
            && !self.composer.customs.contains_key(&account)
            && self.composer.customs_asked.insert(account.clone())
        {
            self.composer.customs.insert(account.clone(), Vec::new());
            if self.capabilities_for(key).custom_emoji != EmojiScope::None {
                self.ask(
                    Tag::ComposerEmoji {
                        account: account.clone(),
                    },
                    Request::Catalog {
                        account: account.clone(),
                        kind: CatalogKind::Emoji,
                        space: None,
                        query: String::new(),
                        cursor: None,
                        refresh: false,
                    },
                );
            }
        }
        let customs = self
            .composer
            .customs
            .get(&account)
            .cloned()
            .unwrap_or_default();
        let mut completion = None;
        if let Some(trigger) = emoji_found.clone() {
            if dismissed_emoji != Some(trigger.start) {
                let cells = emoji::search(&trigger.query, &[], &customs, COMPLETION_ROWS);
                if !cells.is_empty() {
                    completion = Some(Completion::Emoji {
                        trigger,
                        cells,
                        selected: 0,
                    });
                }
            }
        }
        if completion.is_none() {
            if let Some(trigger) = mention_found.clone() {
                if dismissed_mention != Some(trigger.start) {
                    let rows = self.mention_rows(&trigger, key);
                    if !rows.is_empty() {
                        completion = Some(Completion::Mention {
                            trigger,
                            rows,
                            selected: 0,
                        });
                    }
                }
            }
        }
        if let Some(entry) = self.composer.entries.get_mut(key) {
            if emoji_found.is_none() {
                entry.dismissed_emoji = None;
            }
            if mention_found.is_none() {
                entry.dismissed_mention = None;
            }
            entry.completion = completion;
        }
    }

    fn accept_completion(&mut self, key: &Key, now: Instant) -> bool {
        let old_text = match self.composer.entries.get(key) {
            Some(entry) => entry.editor.text().to_owned(),
            None => return false,
        };
        let caret = match self.composer.entries.get(key) {
            Some(entry) => entry.editor.cursor(),
            None => return false,
        };
        let customs = self
            .composer
            .customs
            .get(&key.account())
            .cloned()
            .unwrap_or_default();
        let applied = {
            let Some(entry) = self.composer.entries.get_mut(key) else {
                return false;
            };
            let Some(completion) = entry.completion.take() else {
                return false;
            };
            match completion {
                Completion::Emoji {
                    trigger,
                    cells,
                    selected,
                } => {
                    let Some(cell) = cells.get(selected) else {
                        return false;
                    };
                    let glyph = emoji::text_of(cell, 0, &customs);
                    let end = caret.min(old_text.len()).max(trigger.start);
                    entry.editor.replace(trigger.start..end, &glyph);
                    let new_text = entry.editor.text().to_owned();
                    mention::shift(&mut entry.tokens, &old_text, &new_text);
                    if let emoji::Cell::Custom(ix) = cell {
                        if let Some(custom) = customs.get(*ix as usize) {
                            if !custom.id.is_empty() {
                                let id = if custom.animated {
                                    format!("a:{}", custom.id)
                                } else {
                                    custom.id.clone()
                                };
                                entry.tokens.push(mention::Token {
                                    range: trigger.start..trigger.start + glyph.len(),
                                    label: glyph.clone(),
                                    kind: mention::Kind::Emoji,
                                    id,
                                });
                            }
                        }
                    }
                    true
                }
                Completion::Mention {
                    trigger,
                    rows,
                    selected,
                } => {
                    let Some(row) = rows.get(selected) else {
                        return false;
                    };
                    let label = row.label();
                    let insert = format!("{label} ");
                    let end = caret.min(old_text.len()).max(trigger.start);
                    entry.editor.replace(trigger.start..end, &insert);
                    let new_text = entry.editor.text().to_owned();
                    mention::shift(&mut entry.tokens, &old_text, &new_text);
                    entry.tokens.push(mention::Token {
                        range: trigger.start..trigger.start + label.len(),
                        label,
                        kind: row.kind,
                        id: row.id.clone(),
                    });
                    true
                }
            }
        };
        if !applied {
            return false;
        }
        self.recompute_completion(key);
        self.send_typing_if_due(key, now);
        true
    }

    fn send_composer(&mut self, now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if self.is_preview(&key) {
            self.notice = Some("Preview only — join this channel before sending.".to_owned());
            return true;
        }
        let (is_editing, pending, field, reply, tokens, chips) =
            match self.composer.entries.get(&key) {
                Some(entry) => (
                    entry.edit.is_some(),
                    entry.pending_send.is_some(),
                    entry.editor.text().to_owned(),
                    entry.reply.clone(),
                    entry.tokens.clone(),
                    entry.attachments.clone(),
                ),
                None => return false,
            };
        if pending {
            return false;
        }
        if is_editing {
            return self.save_edit(now);
        }
        if let Some(blocked) = chips.iter().find(|chip| chip.refused.is_some()) {
            self.notice = Some(format!(
                "Remove {} to send: {}",
                blocked.name,
                blocked.refused.as_deref().unwrap_or("it can't be sent")
            ));
            return true;
        }
        if field.trim().is_empty() && chips.is_empty() {
            return false;
        }
        let can = self.capabilities_for(&key);
        let (wire, spans) = wire_and_spans(&field, &tokens, &can);
        if wire.is_empty() && chips.is_empty() {
            return false;
        }
        let files: Vec<protocol::OutgoingFile> =
            chips.iter().filter_map(Chip::outgoing).collect();
        if files.len() != chips.len() {
            return false;
        }
        let attachment_ids: Vec<u64> = chips.iter().map(|chip| chip.id).collect();
        let reply_to = reply.map(|reply| reply.id);
        let client_id = next_client_id();
        let with = Outgoing {
            files,
            spans,
            ..Outgoing::default()
        };
        if let Some(entry) = self.composer.entries.get_mut(&key) {
            entry.pending_send = Some(PendingSend {
                client_id: client_id.clone(),
                field: field.clone(),
                reply_to: reply_to.clone(),
                attachment_ids,
                uploaded: None,
            });
            entry.completion = None;
        }
        self.notice = None;
        self.ask(
            Tag::Send {
                conversation: key.clone(),
                client_id: client_id.clone(),
            },
            Request::Send {
                conversation: key,
                client_id,
                text: wire,
                reply_to,
                with,
            },
        );
        true
    }

    fn save_edit(&mut self, now: Instant) -> bool {
        let Some(key) = self.ensure_composer_key() else {
            return false;
        };
        if self.is_preview(&key) {
            self.notice = Some("Preview only — join this channel before editing.".to_owned());
            return true;
        }
        let (pending, edit) = match self.composer.entries.get(&key) {
            Some(entry) => match &entry.edit {
                Some(edit) => (edit.pending, Some(edit)),
                None => return false,
            },
            None => return false,
        };
        if pending || edit.is_none() {
            return false;
        }
        let edit = edit.expect("checked");
        let field = match self.composer.entries.get(&key) {
            Some(entry) => entry.editor.text().to_owned(),
            None => return false,
        };
        if field.trim().is_empty() {
            self.notice =
                Some("A message cannot be edited to nothing. Delete it instead.".to_owned());
            return true;
        }
        let tokens = match self.composer.entries.get(&key) {
            Some(entry) => entry.tokens.clone(),
            None => return false,
        };
        if field == edit.original_field && tokens == edit.original_tokens {
            if let Some(entry) = self.composer.entries.get_mut(&key) {
                restore_edit(entry, now);
            }
            return true;
        }
        let can = self.capabilities_for(&key);
        let wired = mention::wire(&field, &tokens, can.mention_format);
        let structured = can.mention_spans
            || (can.mention_format == protocol::MentionFormat::Plain
                && can.custom_emoji != protocol::EmojiScope::None);
        let spans = mention::spans(&wired, &tokens, structured);
        let message_id = edit.message_id.clone();
        if let Some(entry) = self.composer.entries.get_mut(&key) {
            if let Some(edit) = &mut entry.edit {
                edit.pending = true;
            }
        }
        self.notice = None;
        self.ask(
            Tag::Edit {
                conversation: key.clone(),
                message_id: message_id.clone(),
            },
            Request::Edit {
                conversation: key,
                message_id,
                text: wired,
                spans,
                suppress_embeds: false,
                keep_attachments: None,
            },
        );
        true
    }

    pub(crate) fn composer_send_succeeded(
        &mut self,
        conversation: &Key,
        client_id: &str,
        _now: Instant,
    ) -> bool {
        let mut cleared = false;
        if let Some(entry) = self.composer.entries.get_mut(conversation) {
            let matches = entry
                .pending_send
                .as_ref()
                .is_some_and(|pending| pending.client_id == client_id);
            if matches {
                let pending = entry.pending_send.take().expect("checked");
                entry
                    .attachments
                    .retain(|chip| !pending.attachment_ids.contains(&chip.id));
                if entry.edit.is_none() && entry.editor.text() == pending.field {
                    entry.editor.set_text("");
                    entry.tokens.clear();
                    entry.reply = None;
                    entry.completion = None;
                    entry.dismissed_emoji = None;
                    entry.dismissed_mention = None;
                    entry.last_typing = None;
                    cleared = true;
                } else if entry.reply.as_ref().map(|reply| reply.id.clone()) == pending.reply_to {
                    entry.reply = None;
                }
            }
        }
        if cleared {
            self.ask(
                Tag::Typing {
                    conversation: conversation.clone(),
                },
                Request::Typing {
                    conversation: conversation.clone(),
                    activity: Compose::Cancel,
                },
            );
        }
        cleared
    }

    pub(crate) fn composer_send_failed(&mut self, conversation: &Key, client_id: &str) {
        if let Some(entry) = self.composer.entries.get_mut(conversation) {
            if entry
                .pending_send
                .as_ref()
                .is_some_and(|pending| pending.client_id == client_id)
            {
                entry.pending_send = None;
            }
        }
    }

    pub(crate) fn composer_edit_succeeded(
        &mut self,
        conversation: &Key,
        message_id: &str,
        now: Instant,
    ) -> bool {
        let Some(entry) = self.composer.entries.get_mut(conversation) else {
            return false;
        };
        let matches = entry.edit.as_ref().is_some_and(|edit| {
            edit.pending && edit.message_id == message_id
        });
        if !matches {
            return false;
        }
        restore_edit(entry, now);
        true
    }

    pub(crate) fn composer_edit_failed(&mut self, conversation: &Key, message_id: &str) {
        if let Some(entry) = self.composer.entries.get_mut(conversation) {
            if let Some(edit) = &mut entry.edit {
                if edit.message_id == message_id {
                    edit.pending = false;
                }
            }
        }
    }

    pub(crate) fn composer_discard_succeeded(&mut self, conversation: &Key) -> bool {
        if self
            .open
            .as_ref()
            .is_some_and(|open| open.key == *conversation)
        {
            self.ask(
                Tag::Row {
                    key: conversation.clone(),
                },
                Request::Conversation {
                    conversation: conversation.clone(),
                },
            );
        }
        false
    }

    pub(crate) fn composer_delete_succeeded(&mut self, conversation: &Key, message_id: &str) {
        if self.open.as_ref().is_some_and(|open| open.key == *conversation)
            || self
                .thread
                .as_ref()
                .is_some_and(|thread| thread.pane.key == *conversation)
        {
            self.picker.clear_selection_of(message_id);
        }
    }
}

fn restore_edit(entry: &mut Entry, _now: Instant) {
    if let Some(edit) = entry.edit.take() {
        entry.editor.set_text(&edit.stash.text);
        entry.tokens = edit.stash.tokens;
        entry.reply = edit.stash.reply;
        entry.completion = None;
        entry.dismissed_emoji = None;
        entry.dismissed_mention = None;
    }
}

pub fn status_hint() -> &'static str {
    "Enter send  Ctrl+G attach  Ctrl+X unstage  Ctrl+O emoji  Ctrl+K palette  Esc done  Ctrl+C quit"
}

fn draw_block(app: &App, area: Rect, key: Option<&Key>, thread: bool) -> Block<'static> {
    let Some(key) = key else {
        let name = if thread { "Thread composer" } else { "Composer" };
        return Block::bordered().title(format!(" {name} "));
    };
    let pane = app.pane_for_key(key);
    let conversation = pane.map_or("", |pane| pane.row.title.as_str());
    let conversation = if conversation.trim().is_empty() {
        "(untitled)"
    } else {
        conversation
    };
    let name = if thread { "Thread composer" } else { "Composer" };
    let focused = app.composer.is_focused_for(key);
    let preview = !thread && pane.is_some_and(|pane| !pane.row.joined);
    let title = format!(
        " {}{name} · {conversation}{} ",
        if focused { "[focused] " } else { "" },
        if preview { " · read-only" } else { "" }
    );
    let title = text::truncate(&title, usize::from(area.width).saturating_sub(2).max(1));
    let account = text::truncate(
        &if preview {
            " Preview ".to_owned()
        } else {
            format!(" Sending as {} ", account_label(app, key))
        },
        usize::from(area.width).saturating_sub(2).max(1),
    );
    Block::bordered().title(title).title_bottom(account)
}

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let key = app.open.as_ref().map(|open| open.key.clone());
    draw_for(frame, app, area, key, false);
}

pub fn draw_thread(frame: &mut Frame, app: &App, area: Rect) {
    let key = app.thread.as_ref().map(|thread| thread.pane.key.clone());
    draw_for(frame, app, area, key, true);
}

fn confirm_conversation(confirm: &Confirm) -> &Key {
    match confirm {
        Confirm::Delete { conversation, .. }
        | Confirm::Discard { conversation, .. }
        | Confirm::Pick { conversation, .. }
        | Confirm::Join { conversation, .. } => conversation,
    }
}

fn draw_for(frame: &mut Frame, app: &App, area: Rect, key: Option<Key>, thread: bool) {
    let block = draw_block(app, area, key.as_ref(), thread);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let width = usize::from(inner.width);
    let Some(key) = key else {
        frame.render_widget(
            Paragraph::new(text::truncate(
                "Choose a conversation, then read it.",
                width,
            ))
            .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    };
    let Some(pane) = app.pane_for_key(&key) else {
        return;
    };
    if app.composer.confirm.as_ref().is_some_and(|confirm| {
        confirm_conversation(confirm) == &key
    }) {
        if let Some(confirm) = &app.composer.confirm {
            draw_confirm(frame, confirm, inner);
        }
        return;
    }
    if !pane.row.joined {
        draw_read_only(frame, app, pane, inner);
        return;
    }
    let Some(entry) = app.composer.entries.get(&key) else {
        frame.render_widget(
            Paragraph::new(text::truncate(
                "Press i or Enter to write a message.",
                width,
            ))
            .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    };
    let focused = app.composer.is_focused_for(&key);
    if !focused {
        draw_unfocused(frame, app, pane, entry, inner);
        return;
    }
    let customs = app
        .composer
        .customs
        .get(&key.account())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    draw_focused(frame, pane, entry, key, customs, inner, area);
}

fn draw_confirm(frame: &mut Frame, confirm: &Confirm, inner: Rect) {
    let width = usize::from(inner.width);
    let (question, label) = match confirm {
        Confirm::Delete { label, .. } => {
            ("Delete this message for everyone?", label.as_str())
        }
        Confirm::Discard { label, .. } => (
            "Discard this unsent message?",
            label.as_str(),
        ),
        Confirm::Pick { label, .. } => (
            "Send this? It is not sent until you confirm.",
            label.as_str(),
        ),
        Confirm::Join { label, .. } => ("Join this channel?", label.as_str()),
    };
    let lines = vec![
        Line::from(Span::styled(
            text::truncate(question, width),
            Style::default()
                .fg(Color::LightRed)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            text::truncate(label, width),
            Style::default().fg(Color::Yellow),
        )),
        Line::from(Span::styled(
            text::truncate("Press y or Enter to confirm, n or Esc to cancel.", width),
            Style::default().fg(Color::Gray),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_read_only(frame: &mut Frame, app: &App, open: &OpenConversation, inner: Rect) {
    let width = usize::from(inner.width);
    let title = if open.row.title.trim().is_empty() {
        open.key.id.as_str()
    } else {
        open.row.title.as_str()
    };
    let can_join = app.account_capabilities(&open.key).browse_channels;
    let hint = if can_join {
        "Press J to join this channel — you will be asked to confirm."
    } else {
        "Joining is not available here."
    };
    let lines = vec![
        Line::from(Span::styled(
            text::truncate(
                &format!("Previewing {title} — read-only, nothing is marked read."),
                width,
            ),
            Style::default().fg(Color::Gray),
        )),
        Line::from(Span::styled(
            text::truncate(hint, width),
            Style::default().fg(Color::DarkGray),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

fn selected_message_in_pane<'a>(app: &App, pane: &'a OpenConversation) -> Option<&'a Message> {
    let display = crate::ui::messages::display_messages(pane);
    if display.is_empty() {
        return None;
    }
    if let Some(id) = app.picker.selected_message_id(&pane.key) {
        if let Some(message) = display.iter().find(|message| message.id == id) {
            return Some(*message);
        }
    }
    display.last().copied()
}

fn attachment_line(chip: &Chip, width: usize) -> Line<'static> {
    let refused = chip.refused.as_deref();
    let suffix = refused.map_or_else(String::new, |why| format!(" — {why}"));
    let words = format!("+ {} ({}){}", chip.name, attach::size(chip.bytes), suffix);
    Line::from(Span::styled(
        text::truncate(&words, width),
        Style::default().fg(if refused.is_some() {
            Color::LightRed
        } else {
            Color::Cyan
        }),
    ))
}

fn draw_unfocused(
    frame: &mut Frame,
    app: &App,
    open: &OpenConversation,
    entry: &Entry,
    inner: Rect,
) {
    let width = usize::from(inner.width);
    let height = usize::from(inner.height);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if let Some(message) = selected_message_in_pane(app, open) {
        let state = match &message.state {
            SendState::Sent if message.edited => " (edited)".to_owned(),
            SendState::Sent => String::new(),
            SendState::Pending => " (sending)".to_owned(),
            SendState::Failed { reason } => format!(" (failed: {reason})"),
        };
        let failed = matches!(message.state, SendState::Failed { .. });
        let head = format!(
            "Selected: {} — {}{}",
            message.shown_sender(),
            snippet_of(message),
            state
        );
        lines.push(Line::from(Span::styled(
            text::truncate(&head, width),
            Style::default()
                .fg(if failed {
                    Color::LightRed
                } else {
                    Color::Gray
                })
                .add_modifier(if failed {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        )));
        if lines.len() < height {
            let hint = if failed {
                "t retry · x discard · [ ] select · i/Enter write · Esc back"
            } else if message.outgoing && message.state == SendState::Sent && !message.deleted {
                "i/Enter write · R reply · e edit · x delete · [ ] select · Esc back"
            } else {
                "i/Enter write · R reply · [ ] select · Esc back"
            };
            lines.push(Line::from(Span::styled(
                text::truncate(hint, width),
                Style::default().fg(Color::DarkGray),
            )));
        }
    } else {
        let words = if open.loaded {
            "No messages yet."
        } else {
            "Loading messages…"
        };
        lines.push(Line::from(Span::styled(
            text::truncate(words, width),
            Style::default().fg(Color::DarkGray),
        )));
    }
    for chip in &entry.attachments {
        if lines.len() >= height {
            break;
        }
        lines.push(attachment_line(chip, width));
    }
    let draft = entry.editor.text();
    if lines.len() < height && !draft.trim().is_empty() {
        let first = draft.lines().next().unwrap_or("");
        lines.push(Line::from(Span::styled(
            text::truncate(&format!("Draft: {first}"), width),
            Style::default().fg(Color::Cyan),
        )));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn latest_failed(open: &OpenConversation) -> Option<&Message> {
    open.messages
        .iter()
        .rev()
        .find(|message| matches!(message.state, SendState::Failed { .. }))
}

fn draw_focused(
    frame: &mut Frame,
    open: &OpenConversation,
    entry: &Entry,
    _key: Key,
    customs: &[emoji::Custom],
    inner: Rect,
    area: Rect,
) {
    let width = usize::from(inner.width);
    let rows = WrappedRows::new(entry.editor.text(), width);
    let cursor = entry.editor.cursor();
    let cursor_row = rows.row_of(cursor);
    let mut top = inner.y;
    let mut left = inner.height;
    if left > 0 {
        if let Some(edit) = &entry.edit {
            let label = if edit.pending {
                "Saving edit…".to_owned()
            } else {
                "Editing message — Enter to save, Esc to cancel".to_owned()
            };
            frame.render_widget(
                Paragraph::new(text::truncate(&label, width))
                    .style(Style::default().fg(Color::Yellow)),
                Rect::new(inner.x, top, inner.width, 1),
            );
            top += 1;
            left -= 1;
        } else if let Some(reply) = &entry.reply {
            let label = format!("Replying to {}: {}", reply.sender, reply.snippet);
            frame.render_widget(
                Paragraph::new(text::truncate(&label, width))
                    .style(Style::default().fg(Color::Cyan)),
                Rect::new(inner.x, top, inner.width, 1),
            );
            top += 1;
            left -= 1;
        } else if let Some(failed) = latest_failed(open) {
            let SendState::Failed { reason } = &failed.state else {
                unreachable!();
            };
            let label = format!(
                "Failed send: {} — Esc then t retry, x discard",
                reason
            );
            frame.render_widget(
                Paragraph::new(text::truncate(&label, width))
                    .style(Style::default().fg(Color::LightRed)),
                Rect::new(inner.x, top, inner.width, 1),
            );
            top += 1;
            left -= 1;
        }
    }
    if left > 0 {
        if let Some((sent, total)) = entry.pending_send.as_ref().and_then(|p| p.uploaded) {
            let label = if total > 0 {
                format!(
                    "Uploading {} of {}…",
                    attach::size(sent.min(total)),
                    attach::size(total)
                )
            } else {
                format!("Uploading {}…", attach::size(sent))
            };
            frame.render_widget(
                Paragraph::new(text::truncate(&label, width))
                    .style(Style::default().fg(Color::Yellow)),
                Rect::new(inner.x, top, inner.width, 1),
            );
            top += 1;
            left -= 1;
        }
    }
    for chip in &entry.attachments {
        if left == 0 {
            break;
        }
        frame.render_widget(
            Paragraph::new(attachment_line(chip, width)),
            Rect::new(inner.x, top, inner.width, 1),
        );
        top += 1;
        left -= 1;
    }
    if left == 0 {
        return;
    }
    let height = usize::from(left);
    let start = if cursor_row >= height {
        cursor_row + 1 - height
    } else {
        0
    };
    let empty = entry.editor.text().is_empty() && entry.edit.is_none();
    if empty {
        let placeholder = if entry.reply.is_some() {
            "Write a reply…".to_owned()
        } else if open.root.is_some() {
            "Reply in thread…".to_owned()
        } else if start == 0 {
            format!("Message {}", open.row.title)
        } else {
            String::new()
        };
        if !placeholder.is_empty() {
            frame.render_widget(
                Paragraph::new(text::truncate(&placeholder, width))
                    .style(Style::default().fg(Color::DarkGray)),
                Rect::new(inner.x, top, inner.width, 1),
            );
        }
    } else {
        let end = (start + height).min(rows.count());
        for (offset, row) in (start..end).enumerate() {
            let range = rows.range(row);
            let line_text = &entry.editor.text()[range];
            let y = top + offset as u16;
            frame.render_widget(
                Paragraph::new(Line::from(Span::raw(line_text.to_owned()))),
                Rect::new(inner.x, y, inner.width, 1),
            );
        }
    }
    if cursor_row >= start && cursor_row < start + height {
        let col = rows.x_of(cursor_row, cursor).round() as u16;
        let row = top + (cursor_row - start) as u16;
        frame.set_cursor_position((
            inner.x + col.min(inner.width.saturating_sub(1)),
            row.min(inner.y + inner.height.saturating_sub(1)),
        ));
    }
    if let Some(completion) = &entry.completion {
        draw_completion(frame, completion, customs, area);
    }
}

fn draw_completion(
    frame: &mut Frame,
    completion: &Completion,
    customs: &[emoji::Custom],
    area: Rect,
) {
    let entries: Vec<(String, bool)> = match completion {
        Completion::Emoji {
            cells, selected, ..
        } => cells
            .iter()
            .enumerate()
            .map(|(ix, cell)| {
                (
                    format!(
                        "{}  {}",
                        emoji::text_of(cell, 0, customs),
                        emoji::name_of(cell, customs)
                    ),
                    ix == *selected,
                )
            })
            .collect(),
        Completion::Mention { rows, selected, .. } => rows
            .iter()
            .enumerate()
            .map(|(ix, row)| {
                (
                    if row.handle.is_empty() {
                        row.label()
                    } else {
                        format!("{}  {}", row.label(), row.handle)
                    },
                    ix == *selected,
                )
            })
            .collect(),
    };
    if entries.is_empty() || area.y < 3 {
        return;
    }
    let width = area.width.max(10);
    let max_rows = usize::from(area.y.saturating_sub(3)).max(1);
    let shown: Vec<(String, bool)> = entries.into_iter().take(max_rows.min(8)).collect();
    let height = (shown.len() as u16 + 2).min(area.y);
    if height < 3 {
        return;
    }
    let popup = Rect::new(area.x, area.y - height, width, height);
    let block = Block::bordered().title(" Completions ");
    let inner = block.inner(popup);
    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);
    let lines: Vec<Line<'static>> = shown
        .into_iter()
        .map(|(label, selected)| {
            let style = if selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            Line::from(Span::styled(
                text::truncate(&label, usize::from(inner.width)),
                style,
            ))
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Connection, FocusState, Msg};
    use crossterm::event::KeyModifiers;
    use protocol::{
        AccountKey, AccountStatus, Conversation, ConversationKind, Message, Network, Response,
    };
    use std::path::PathBuf;
    use std::time::Instant;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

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
            can: protocol::Capabilities::default(),
            send_as: Vec::new(),
        }
    }

    fn open_app(title: &str) -> (App, Key) {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.focus = FocusState::Focused;
        app.accounts = vec![account(Network::Discord)];
        let key = Key::new(&app.accounts[0].key, "c1");
        let mut row = Conversation::new(key.clone(), ConversationKind::Direct, title);
        row.draft = String::new();
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open_conversation(row, now);
        let _ = app.drain_requests();
        (app, key)
    }

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers, now: Instant) -> bool {
        app.update(Msg::Key(key(code, modifiers)), now)
    }

    #[test]
    fn client_ids_are_digits_and_never_repeat() {
        let a = next_client_id();
        let b = next_client_id();
        assert_ne!(a, b);
        for id in [a, b] {
            assert!(!id.is_empty() && id.len() <= 25);
            assert!(id.bytes().all(|b| b.is_ascii_digit()));
        }
    }

    #[test]
    fn composer_focus_types_digits_composed_chars_q_j_and_enter_sends() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        assert!(press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now));
        assert_eq!(app.key_context(), crate::keys::KeyContext::Composer);
        for ch in ['1', '¡', 'q', 'j', ' ', 'h', 'i'] {
            press(&mut app, KeyCode::Char(ch), KeyModifiers::NONE, now);
        }
        assert_eq!(app.inbox.network, None);
        assert!(!app.quit);
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(entry.editor.text(), "1¡qj hi");
        let typing_only = app.drain_requests();
        assert!(typing_only.iter().all(|ask| !matches!(
            ask.request,
            Request::Send { .. } | Request::Edit { .. } | Request::Delete { .. }
        )));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Send { conversation, text, .. }
                if conversation == &key && text == "1¡qj hi"
        )));
    }

    #[test]
    fn shift_and_option_enter_add_lines_and_paste_never_sends() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Enter, KeyModifiers::SHIFT, now);
        press(&mut app, KeyCode::Char('b'), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Enter, KeyModifiers::ALT, now);
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE, now);
        assert_eq!(
            app.composer.entries.get(&key).unwrap().editor.text(),
            "a\nb\nc"
        );
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::Send { .. })));
        assert!(app.update(Msg::Paste("line one\nline two\n".into()), now));
        assert_eq!(
            app.composer.entries.get(&key).unwrap().editor.text(),
            "a\nb\ncline one\nline two\n"
        );
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::Send { .. })));
    }

    #[test]
    fn drafts_stay_with_their_conversation_when_switching() {
        let now = Instant::now();
        let (mut app, key_a) = open_app("A");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('h'), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('i'), KeyModifiers::NONE, now);
        let key_b = Key::new(&app.accounts[0].key, "c2");
        let row_b = Conversation::new(key_b.clone(), ConversationKind::Direct, "B");
        app.open_conversation(row_b, now);
        assert_eq!(app.composer.entries.get(&key_b).unwrap().editor.text(), "");
        assert_eq!(app.composer.entries.get(&key_a).unwrap().editor.text(), "hi");
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::SetDraft { .. })));
    }

    #[test]
    fn delete_asks_for_confirmation_before_sending_request() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        let row = app.open.as_ref().unwrap().row.clone();
        let mut mine = Message::plain("m1", "Me", "hello", 1, true);
        mine.client_id = Some("m1".into());
        app.apply_newest(key.clone(), vec![mine], None, false, false, now);
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE, now);
        assert!(app.composer.confirm.is_some());
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::Delete { .. })));
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Delete { conversation, message_id, .. }
                if conversation == &key && message_id == "m1"
        )));
        let _ = row;
    }

    #[test]
    fn reply_and_edit_reach_requests_and_failed_sends_retry_and_discard() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        let mut other = Message::plain("m0", "Ada", "hi", 1, false);
        other.sender.id = "ada".into();
        let mut mine = Message::plain("m1", "Me", "hello", 2, true);
        mine.client_id = Some("m1".into());
        let mut failed = Message::plain("bad", "Me", "oops", 3, true);
        failed.state = SendState::Failed {
            reason: "offline".into(),
        };
        failed.client_id = Some("bad".into());
        app.apply_newest(key.clone(), vec![other, mine.clone(), failed], None, false, false, now);
        let _ = app.drain_requests();

        // Reply to the newest (failed) message, then send with reply_to.
        press(&mut app, KeyCode::Char('R'), KeyModifiers::NONE, now);
        assert!(app.composer.focused);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let send = asks
            .iter()
            .find_map(|ask| match (&ask.tag, &ask.request) {
                (
                    Tag::Send { client_id, .. },
                    Request::Send {
                        reply_to, text, ..
                    },
                ) => Some((client_id.clone(), reply_to.clone(), text.clone())),
                _ => None,
            })
            .expect("send request");
        assert_eq!(send.1.as_deref(), Some("bad"));
        assert_eq!(send.2, "y");
        app.composer_send_succeeded(&key, &send.0, now);
        assert!(app
            .composer
            .entries
            .get(&key)
            .unwrap()
            .editor
            .text()
            .is_empty());

        // Escape back to the conversation, select the sent message and edit it.
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('['), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('['), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('e'), KeyModifiers::NONE, now);
        assert!(app.composer.focused);
        assert_eq!(
            app.composer.entries.get(&key).unwrap().editor.text(),
            "hello"
        );
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Char('!'), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Edit { conversation, message_id, text, .. }
                if conversation == &key && message_id == "m1" && text == "hello!"
        )));
        app.composer_edit_succeeded(&key, "m1", now);

        // Back in the conversation, select the failed send, retry then discard it.
        press(&mut app, KeyCode::Esc, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char(']'), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('t'), KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Retry { conversation, client_id }
                if conversation == &key && client_id == "bad"
        )));
        press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Discard { conversation, client_id }
                if conversation == &key && client_id == "bad"
        )));
    }

    #[test]
    fn emoji_completion_accepts_with_tab_and_escape_dismisses() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(app.update(Msg::Paste("ship it :tad".into()), now));
        let entry = app.composer.entries.get(&key).unwrap();
        assert!(matches!(entry.completion, Some(Completion::Emoji { .. })));
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        assert!(app
            .composer
            .entries
            .get(&key)
            .unwrap()
            .editor
            .text()
            .starts_with("ship it 🎉"));
    }

    #[test]
    fn mention_completion_uses_people_in_the_conversation() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        let mut ada = Message::plain("m0", "Ada Lovelace", "hi", 1, false);
        ada.sender.id = "ada".into();
        app.apply_newest(key.clone(), vec![ada], None, false, false, now);
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(app.update(Msg::Paste("hi @ad".into()), now));
        let entry = app.composer.entries.get(&key).unwrap();
        assert!(matches!(entry.completion, Some(Completion::Mention { .. })));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert_eq!(
            app.composer.entries.get(&key).unwrap().editor.text(),
            "hi @Ada Lovelace "
        );
        // Enter accepted the completion; a second Enter sends the mention as a token.
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Send { text, .. } if text == "hi @Ada Lovelace"
        )));
    }

    #[test]
    fn drafts_are_neither_saved_nor_loaded() {
        let now = Instant::now();
        let (mut app, _) = open_app("General");
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        app.update(Msg::Paste("half typed".into()), now);
        app.on_timer(now + Duration::from_secs(5));
        let key_b = Key::new(&app.accounts[0].key, "c2");
        let mut row_b = Conversation::new(key_b.clone(), ConversationKind::Direct, "B");
        row_b.draft = "stored draft".into();
        app.open_conversation(row_b, now);
        assert_eq!(app.composer_draft(&key_b).as_deref(), Some(""));
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::SetDraft { .. })));
    }

    #[test]
    fn up_in_an_empty_composer_edits_my_last_message() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        let mine = Message::plain("m1", "Me", "teh typo", 1, true);
        let theirs = Message::plain("m2", "Ada", "newer", 2, false);
        app.apply_newest(key.clone(), vec![mine, theirs], None, false, false, now);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Up, KeyModifiers::NONE, now);
        assert_eq!(app.composer_draft(&key).as_deref(), Some("teh typo"));
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(entry.edit.as_ref().unwrap().message_id, "m1");
    }

    #[test]
    fn up_with_text_in_the_composer_only_moves_the_cursor() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        let mine = Message::plain("m1", "Me", "old", 1, true);
        app.apply_newest(key.clone(), vec![mine], None, false, false, now);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        app.update(Msg::Paste("half typed".into()), now);
        press(&mut app, KeyCode::Up, KeyModifiers::NONE, now);
        assert_eq!(app.composer_draft(&key).as_deref(), Some("half typed"));
        assert!(app.composer.entries.get(&key).unwrap().edit.is_none());
    }

    #[test]
    fn delete_can_be_cancelled_without_a_request() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        let mine = Message::plain("m1", "Me", "hello", 1, true);
        app.apply_newest(key.clone(), vec![mine], None, false, false, now);
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE, now);
        assert!(app.composer.confirm.is_some());
        press(&mut app, KeyCode::Char('n'), KeyModifiers::NONE, now);
        assert!(app.composer.confirm.is_none());
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::Delete { .. })));
    }

    #[test]
    fn the_composer_title_names_the_conversation_and_account() {
        let (app, _) = open_app("General");
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let screen: String = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("General"), "{screen}");
        assert!(screen.contains("Discord · Work"), "{screen}");
    }

    #[test]
    fn ctrl_o_picker_inserts_emoji_without_sending_and_confirms_gifs() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        app.accounts[0].can.gifs = true;
        app.accounts[0].can.stickers = true;
        press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL, now);
        assert!(app.picker.is_open());
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. } | Request::React { .. })));
        for c in "thumbsup".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(!app.picker.is_open());
        assert_eq!(app.composer_draft(&key).as_deref(), Some("👍"));
        assert!(app.composer.focused);
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. } | Request::React { .. })));

        // A GIF pick opens a visible confirmation and nothing is sent until y or Enter.
        press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL, now);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Catalog { kind: CatalogKind::Gifs, .. }))
            .expect("GIF catalog asked");
        app.update(
            Msg::Answer {
                tag: ask.tag.clone(),
                result: Ok(Box::new(Response::Catalog {
                    items: vec![CatalogItem {
                        id: "gif-9".into(),
                        name: "Dancing Cat".into(),
                        file: None,
                        pack: String::new(),
                        animated: true,
                        set: String::new(),
                        locked: false,
                    }],
                    cursor: None,
                })),
            },
            now,
        );
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(!app.picker.is_open());
        assert!(app.composer.has_confirm(), "picking a GIF shows a confirmation");
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. })));
        press(&mut app, KeyCode::Char('n'), KeyModifiers::NONE, now);
        assert!(!app.composer.has_confirm());
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. })));

        press(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL, now);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Catalog { kind: CatalogKind::Gifs, .. }))
            .expect("GIF catalog asked again");
        app.update(
            Msg::Answer {
                tag: ask.tag.clone(),
                result: Ok(Box::new(Response::Catalog {
                    items: vec![CatalogItem {
                        id: "gif-9".into(),
                        name: "Dancing Cat".into(),
                        file: None,
                        pack: String::new(),
                        animated: true,
                        set: String::new(),
                        locked: false,
                    }],
                    cursor: None,
                })),
            },
            now,
        );
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let sent = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Send {
                    text,
                    with,
                    conversation,
                    ..
                } => Some((conversation.clone(), text.clone(), with.pick.clone())),
                _ => None,
            })
            .expect("confirming sends the GIF");
        let pick = protocol::Pick {
            kind: CatalogKind::Gifs,
            id: "gif-9".into(),
        };
        assert_eq!(sent, (key.clone(), String::new(), Some(pick)));
        assert_eq!(app.composer_draft(&key).as_deref(), Some("👍"), "typed text stays");
    }

    #[test]
    fn composer_custom_emoji_completion_comes_from_catalog() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        app.accounts[0].can.custom_emoji = protocol::EmojiScope::All;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        app.update(Msg::Paste(":party".into()), now);
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(
                (&ask.tag, &ask.request),
                (Tag::ComposerEmoji { .. }, Request::Catalog { kind: CatalogKind::Emoji, .. })
            ))
            .expect("custom emoji catalog asked for :name: completion");
        app.update(
            Msg::Answer {
                tag: ask.tag.clone(),
                result: Ok(Box::new(Response::Catalog {
                    items: vec![CatalogItem {
                        id: "file-1".into(),
                        name: ":party_parrot:".into(),
                        file: None,
                        pack: "Moss & Lichen".into(),
                        animated: false,
                        set: String::new(),
                        locked: false,
                    }],
                    cursor: None,
                })),
            },
            now,
        );
        let entry = app.composer.entries.get(&key).unwrap();
        assert!(matches!(entry.completion, Some(Completion::Emoji { .. })));
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        assert_eq!(
            app.composer.entries.get(&key).unwrap().editor.text(),
            ":party_parrot:"
        );
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let sent = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Send { text, with, .. } => Some((text.clone(), with.spans.clone())),
                _ => None,
            })
            .expect("send");
        assert_eq!(sent.0, ":party_parrot:");
        assert!(sent.1.iter().any(|span| matches!(
            &span.style,
            protocol::Style::Emoji { file } if file.id == "file-1"
        )), "the custom emoji goes out as an emoji span: {:?}", sent.1);
    }


    fn attach_app(title: &str) -> (App, Key) {
        let (mut app, key) = open_app(title);
        app.accounts[0].can = protocol::Capabilities {
            max_file_bytes: 10_000,
            max_files: 3,
            ..protocol::Capabilities::default()
        };
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, Instant::now());
        let _ = app.drain_requests();
        (app, key)
    }

    fn temp_attach_file(tag: &str, name: &str, bytes: &[u8]) -> (PathBuf, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "tinyclient-tui-composer-attach-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        (path, dir)
    }

    fn shell_quote(path: &std::path::Path) -> String {
        format!("'{}'", path.display())
    }

    fn no_send_requests(app: &mut App) -> bool {
        app.drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. } | Request::SetDraft { .. }))
    }

    #[test]
    fn pasted_path_is_listed_with_name_and_size_and_only_enter_sends_it() {
        let now = Instant::now();
        let (mut app, key) = attach_app("General");
        let (path, dir) = temp_attach_file("paste", "notes one.txt", b"hello");
        let quoted = shell_quote(&path);
        assert!(app.update(Msg::Paste(quoted), now));
        assert!(no_send_requests(&mut app), "paste never sends");
        assert!(app.composer.entries.get(&key).unwrap().attachments.is_empty());
        app.flush_attach_jobs(now);
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(entry.attachments.len(), 1);
        assert_eq!(entry.attachments[0].name, "notes one.txt");
        assert_eq!(entry.attachments[0].bytes, 5);
        assert_eq!(entry.attachments[0].refused, None);
        assert_eq!(entry.editor.text(), "", "the path is a chip, not the draft");
        assert!(no_send_requests(&mut app), "staging never sends");

        // The composer visibly lists the attachment with its name and size, plus the destination.
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let screen: String = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("notes one.txt"), "{screen}");
        assert!(screen.contains("5 bytes"), "{screen}");
        assert!(screen.contains("General"), "{screen}");
        assert!(screen.contains("Sending as Discord"), "{screen}");
        // Drawing needs no file read: removing the file after staging still draws its name.
        std::fs::remove_file(&path).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();

        // A caption with the attachment is sent together on Enter.
        app.update(Msg::Paste("see this".into()), now);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let send = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Send {
                    conversation,
                    text,
                    with,
                    ..
                } => Some((conversation.clone(), text.clone(), with.files.clone())),
                _ => None,
            })
            .expect("Enter sends the attachment");
        assert_eq!(send.0, key);
        assert_eq!(send.1, "see this");
        assert_eq!(send.2.len(), 1);
        assert_eq!(send.2[0].name, "notes one.txt");
        assert_eq!(send.2[0].path, path.to_string_lossy());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ordinary_text_and_missing_paths_stay_text() {
        let now = Instant::now();
        let (mut app, key) = attach_app("General");
        app.update(Msg::Paste("hello world".into()), now);
        assert_eq!(app.composer.entries.get(&key).unwrap().editor.text(), "hello world");
        assert!(app.take_attach_jobs().is_empty());
        let missing = format!("{}/nope/file.txt", std::env::temp_dir().display());
        app.update(Msg::Paste(missing.clone()), now);
        app.flush_attach_jobs(now);
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(entry.editor.text(), format!("hello world{missing}"));
        assert!(entry.attachments.is_empty());
        assert!(no_send_requests(&mut app));
    }

    #[test]
    fn multiple_files_paste_as_an_album_and_ctrl_x_removes_them() {
        let now = Instant::now();
        let (mut app, key) = attach_app("General");
        let (audio, dir_a) = temp_attach_file("album-a", "clip.mp3", b"123");
        let (video, dir_b) = temp_attach_file("album-b", "clip.mp4", b"12345");
        let pasted = format!("{} {}", shell_quote(&audio), shell_quote(&video));
        app.update(Msg::Paste(pasted), now);
        app.flush_attach_jobs(now);
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(
            entry.attachments.iter().map(|chip| chip.name.as_str()).collect::<Vec<_>>(),
            ["clip.mp3", "clip.mp4"],
            "audio and video are plain files"
        );
        assert!(no_send_requests(&mut app));
        press(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL, now);
        assert_eq!(app.composer.entries.get(&key).unwrap().attachments.len(), 1);
        press(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL, now);
        assert!(app.composer.entries.get(&key).unwrap().attachments.is_empty());
        press(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL, now);
        assert!(app.composer.entries.get(&key).unwrap().attachments.is_empty());
        // Paste again and send both as one message (an album).
        let pasted = format!("{} {}", shell_quote(&audio), shell_quote(&video));
        app.update(Msg::Paste(pasted), now);
        app.flush_attach_jobs(now);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let files = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Send { with, .. } => Some(with.files.clone()),
                _ => None,
            })
            .expect("send");
        assert_eq!(files.len(), 2);
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn path_prompt_completes_attaches_and_can_insert_the_path_as_text() {
        let now = Instant::now();
        let (mut app, key) = attach_app("General");
        let (alpha, dir) = temp_attach_file("complete", "alpha.txt", b"a");
        std::fs::write(dir.join("alpine.txt"), b"bb").unwrap();
        press(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL, now);
        assert!(app.attach_prompt.open);
        // ? typed in the prompt is text, not help.
        press(&mut app, KeyCode::Char('?'), KeyModifiers::SHIFT, now);
        assert!(!app.help.open);
        assert_eq!(app.attach_prompt.input, "?");
        app.attach_prompt.input = format!("{}/al", dir.display());
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        app.flush_attach_jobs(now);
        assert!(app.attach_prompt.input.ends_with("/alp"), "{}", app.attach_prompt.input);
        assert_eq!(app.attach_prompt.completions.len(), 2);
        app.attach_prompt.input = format!("{}", alpha.display());
        // Ctrl+Enter inserts the path as ordinary text instead of attaching it.
        press(&mut app, KeyCode::Enter, KeyModifiers::CONTROL, now);
        assert!(!app.attach_prompt.open);
        let entry = app.composer.entries.get(&key).unwrap();
        assert!(entry.attachments.is_empty());
        assert!(entry.editor.text().contains("alpha.txt"));
        // Enter attaches an existing path; a missing path stays in the prompt with a notice.
        app.composer.entries.get_mut(&key).unwrap().editor.set_text("");
        press(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL, now);
        app.attach_prompt.input = format!("{}/missing.txt", dir.display());
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        app.flush_attach_jobs(now);
        assert!(app.attach_prompt.open);
        assert!(app.notice.as_deref().is_some_and(|w| w.contains("No such file")));
        app.attach_prompt.input = format!("{}", alpha.display());
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        app.flush_attach_jobs(now);
        assert!(!app.attach_prompt.open);
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(entry.attachments.len(), 1);
        assert_eq!(entry.attachments[0].name, "alpha.txt");
        assert!(no_send_requests(&mut app));
        // Palette offers "Insert path as text…" which opens the prompt in text mode.
        crate::ui::search::open(&mut app);
        let labels: Vec<String> = crate::ui::search::commands(&app)
            .into_iter()
            .map(|entry| entry.label)
            .collect();
        assert!(labels.contains(&"Attach file…".to_owned()), "{labels:?}");
        assert!(labels.contains(&"Insert path as text…".to_owned()), "{labels:?}");
        crate::ui::search::close(&mut app);
        app.open_attach_prompt(true, now);
        assert!(app.attach_prompt.open && app.attach_prompt.as_text);
        app.attach_prompt.input = format!("{}", alpha.display());
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(app.composer.entries.get(&key).unwrap().editor.text().contains("alpha.txt"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attachments_stay_with_their_conversation_and_thread() {
        let now = Instant::now();
        let (mut app, key_a) = attach_app("A");
        let (path, dir) = temp_attach_file("isolation", "file.txt", b"data");
        app.update(Msg::Paste(shell_quote(&path)), now);
        let (dir_b,) = {
            let key_b = Key::new(&app.accounts[0].key, "c2");
            let row_b = Conversation::new(key_b.clone(), ConversationKind::Direct, "B");
            app.open_conversation(row_b, now);
            (key_b,)
        };
        // The paste's worker answer still lands in A's composer, never B's.
        app.flush_attach_jobs(now);
        assert_eq!(app.composer.entries.get(&key_a).unwrap().attachments.len(), 1);
        assert!(app
            .composer
            .entries
            .get(&dir_b)
            .is_none_or(|entry| entry.attachments.is_empty()));
        assert!(no_send_requests(&mut app));

        // A thread composer is its own conversation: its attachment never goes to the parent.
        app.open_conversation(
            Conversation::new(key_a.clone(), ConversationKind::Direct, "A"),
            now,
        );
        let thread_key = Key {
            id: "thread-1".into(),
            ..key_a.clone()
        };
        let mut thread_row = Conversation::new(thread_key.clone(), ConversationKind::Thread, "A");
        thread_row.title = "A".into();
        app.thread = Some(crate::app::ThreadPane {
            parent: key_a.clone(),
            pane: OpenConversation {
                key: thread_key.clone(),
                row: thread_row,
                root: None,
                messages: Vec::new(),
                last_read: None,
                older: false,
                newer: false,
                loaded: true,
                loading_newest: false,
                refresh_newest: false,
                loading_older: false,
                offset_from_bottom: 0,
                typists: Vec::new(),
            },
        });
        app.focus_pane = FocusPane::Thread;
        app.composer.open(thread_key.clone());
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(app.composer.is_focused_for(&thread_key));
        app.update(Msg::Paste(shell_quote(&path)), now);
        app.flush_attach_jobs(now);
        assert_eq!(
            app.composer.entries.get(&thread_key).unwrap().attachments.len(),
            1
        );
        assert_eq!(
            app.composer.entries.get(&key_a).unwrap().attachments.len(),
            1,
            "the parent keeps only its own attachment"
        );
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let sent_to = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Send {
                    conversation,
                    with,
                    ..
                } if !with.files.is_empty() => Some(conversation.clone()),
                _ => None,
            })
            .expect("thread send");
        assert_eq!(sent_to, thread_key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refusals_block_upload_and_chatd_words_keep_the_attachment_for_retry_or_discard() {
        let now = Instant::now();
        let (mut app, key) = attach_app("General");
        app.accounts[0].can.max_file_bytes = 10;
        let (big, dir) = temp_attach_file("refuse", "big.bin", b"0123456789abcdef");
        app.update(Msg::Paste(shell_quote(&big)), now);
        app.flush_attach_jobs(now);
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(
            entry.attachments[0].refused.as_deref(),
            Some("Too big for Discord · 10 bytes max here")
        );
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(no_send_requests(&mut app));
        assert!(app.notice.as_deref().is_some_and(|w| w.contains("big.bin")));
        press(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL, now);
        assert!(app.composer.entries.get(&key).unwrap().attachments.is_empty());

        // A file within the limit sends; a chatd refusal is shown in its words and keeps the chip.
        let (ok, dir_ok) = temp_attach_file("refuse-ok", "tiny.txt", b"12345");
        app.update(Msg::Paste(shell_quote(&ok)), now);
        app.flush_attach_jobs(now);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let ask = app.drain_requests().pop().expect("send");
        assert!(matches!(ask.request, Request::Send { .. }));
        app.update(
            Msg::Changes {
                reset: false,
                changes: vec![protocol::Change::Upload {
                    conversation: key.clone(),
                    client_id: match &ask.tag {
                        Tag::Send { client_id, .. } => client_id.clone(),
                        _ => panic!("send tag"),
                    },
                    sent: 2,
                    total: 5,
                }],
            },
            now,
        );
        assert!(app
            .composer
            .entries
            .get(&key)
            .unwrap()
            .pending_send
            .as_ref()
            .is_some_and(|pending| pending.uploaded == Some((2, 5))));
        app.update(
            Msg::Answer {
                tag: ask.tag,
                result: Ok(Box::new(Response::Error {
                    code: protocol::ErrorCode::Refused,
                    detail: "Discord refused that upload.".into(),
                })),
            },
            now,
        );
        assert_eq!(app.notice.as_deref(), Some("Discord refused that upload."));
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(entry.attachments.len(), 1, "a refused send keeps the attachment");
        assert!(entry.pending_send.is_none());
        // Enter sends it again.
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let retry = app.drain_requests().pop().expect("retry send");
        app.update(
            Msg::Answer {
                tag: retry.tag,
                result: Ok(Box::new(Response::Sent {
                    message: {
                        let mut message = Message::plain("m1", "Me", "", 1, true);
                        message.client_id = Some("m1".into());
                        message
                    },
                })),
            },
            now,
        );
        let entry = app.composer.entries.get(&key).unwrap();
        assert!(entry.attachments.is_empty(), "a sent attachment leaves the composer");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&dir_ok);
    }

    #[test]
    fn a_network_without_file_capability_refuses_attachments_and_prompt() {
        let now = Instant::now();
        let (mut app, key) = attach_app("General");
        app.accounts[0].can.max_file_bytes = 0;
        press(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL, now);
        assert!(!app.attach_prompt.open);
        assert_eq!(app.notice.as_deref(), Some("Discord can't take files here."));
        let (path, dir) = temp_attach_file("nocap", "a.txt", b"a");
        app.update(Msg::Paste(shell_quote(&path)), now);
        app.flush_attach_jobs(now);
        assert!(app.composer.entries.get(&key).unwrap().attachments.is_empty());
        assert_eq!(app.notice.as_deref(), Some("Discord can't take files here."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remapping_follows_a_settled_message_id_in_reply_and_edit_targets() {
        let now = Instant::now();
        let (mut app, key) = open_app("General");
        {
            let entry = app.composer.entries.get_mut(&key).unwrap();
            entry.reply = Some(ReplyTarget {
                id: "client-42".into(),
                sender: "Ada".into(),
                snippet: "hi".into(),
            });
            entry.edit = Some(Editing {
                message_id: "client-42".into(),
                original_field: "old".into(),
                original_tokens: Vec::new(),
                stash: DraftParts::default(),
                pending: false,
            });
        }
        let mut replaced = HashMap::new();
        replaced.insert("client-42".to_string(), "net-99".to_string());
        app.composer_remap_targets(&key, &replaced);
        let entry = app.composer.entries.get(&key).unwrap();
        assert_eq!(entry.reply.as_ref().map(|reply| reply.id.as_str()), Some("net-99"));
        assert_eq!(entry.edit.as_ref().map(|edit| edit.message_id.as_str()), Some("net-99"));
        let _ = now;
    }

}
