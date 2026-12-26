//! Reactions, message selection and the emoji, sticker and GIF picker.
//!
//! The emoji table, search, skin tones and frequently used storage are copied from
//! `crates/tinyclient/src/gui/picker/{emoji,table}.rs`. Custom emoji, stickers and GIFs come
//! from `Request::Catalog`, asked when their tab opens (or when a search changes). Pictures are
//! not drawn here: the places task A plugs a picture in are marked `IMAGE HOOK`, and until then
//! custom emoji, stickers and GIFs are shown by name.

pub(crate) mod emoji;
mod table;

use crate::app::{App, Tag};
use crate::text;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use protocol::{
    AccountKey, CatalogItem, CatalogKind, EmojiScope, Key, MessageKind, Network, Pick, Reaction,
    ReactionRules, Request, ReactionSet,
};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A GIF or sticker search waits for the keys to rest this long.
const QUIET: Duration = Duration::from_millis(300);
/// One emoji cell in the grid, including the gap after it.
const CELL_WIDTH: usize = 10;
const MAX_OVERLAY_W: u16 = 72;
const MAX_OVERLAY_H: u16 = 18;

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn next_token() -> u64 {
    NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

/// One tab of the picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Emoji,
    Gifs,
    Stickers,
}

impl Tab {
    pub fn label(self) -> &'static str {
        match self {
            Tab::Emoji => "Emoji",
            Tab::Gifs => "GIFs",
            Tab::Stickers => "Stickers",
        }
    }

    fn kind(self) -> CatalogKind {
        match self {
            Tab::Emoji => CatalogKind::Emoji,
            Tab::Gifs => CatalogKind::Gifs,
            Tab::Stickers => CatalogKind::Stickers,
        }
    }
}

/// What choosing an entry in the picker gives back.
#[derive(Debug, Clone, PartialEq)]
pub enum Picked {
    /// A Unicode emoji in the chosen skin tone.
    Emoji(String),
    /// A custom emoji from the account's catalog.
    Custom {
        name: String,
        id: String,
        animated: bool,
    },
    /// A sticker or GIF for the composer to send.
    Pick(Pick),
}

/// Why the picker is open.
#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    Reaction { conversation: Key, message_id: String },
    Composer,
}

#[derive(Debug, Clone)]
struct Setup {
    account: AccountKey,
    network: Network,
    /// The conversation's Space, for a custom emoji catalog narrowed to one Space.
    space: Option<Key>,
    purpose: Purpose,
    rules: Option<ReactionRules>,
    tabs: Vec<Tab>,
    open: Tab,
    /// The account's custom emoji scope; reaction rules may narrow it further.
    custom_scope: EmojiScope,
    /// The reactions already on the target message, for the "mine" footer hint.
    message_reactions: Vec<Reaction>,
}

#[derive(Debug, Default)]
struct CatalogState {
    items: Vec<CatalogItem>,
    cursor: Option<String>,
    query: String,
    token: Option<u64>,
    loading: bool,
    loaded: bool,
    failed: Option<String>,
    selected: usize,
    scroll: usize,
}

impl CatalogState {
    fn invalidate(&mut self) {
        self.token = None;
        self.query.clear();
        self.items.clear();
        self.cursor = None;
        self.loading = false;
        self.loaded = false;
        self.failed = None;
        self.selected = 0;
        self.scroll = 0;
    }
}

type AskPair = (Tag, Request);

#[derive(Debug, Default)]
pub struct PickerOutcome {
    pub dirty: bool,
    pub asks: Vec<AskPair>,
    pub react: Option<(String, Picked)>,
    pub notice: Option<String>,
}

#[derive(Debug, Default)]
struct InnerOutcome {
    dirty: bool,
    asks: Vec<AskPair>,
    picked: Option<Picked>,
    notice: Option<String>,
    close: bool,
}

#[derive(Debug)]
pub struct Picker {
    setup: Setup,
    tab: Tab,
    query: String,
    customs: Vec<emoji::Custom>,
    recent: Vec<String>,
    rows: Vec<emoji::Row>,
    sections: emoji::Sections,
    selected: Option<(usize, usize)>,
    emoji_scroll: usize,
    tone: usize,
    custom_asked: bool,
    custom_space: Option<Key>,
    custom_token: Option<u64>,
    custom_cursor: Option<String>,
    custom_loading: bool,
    custom_failed: Option<String>,
    gifs: CatalogState,
    stickers: CatalogState,
    columns: usize,
    grid_rows: usize,
    pending: Option<(Instant, Tab)>,
}

fn overlay_rect(width: u16, height: u16) -> Rect {
    let body_height = height.saturating_sub(1);
    let w = width.saturating_sub(4).clamp(1, MAX_OVERLAY_W);
    let h = body_height
        .saturating_sub(2)
        .clamp(1, MAX_OVERLAY_H);
    let x = width.saturating_sub(w) / 2;
    let y = body_height.saturating_sub(h) / 2;
    Rect::new(x, y, w.min(width), h.min(body_height.max(1)))
}

#[derive(Debug, Clone, Copy)]
struct PickerGeometry {
    rect: Rect,
    inner: Rect,
    grid: Rect,
}

fn rect_has(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x + rect.width
        && row >= rect.y
        && row < rect.y + rect.height
}

/// The overlay, its inside and the grid/list area inside it. Drawing and mouse hit-testing both
/// use this one computation.
fn picker_geometry(width: u16, height: u16, tabs: usize) -> Option<PickerGeometry> {
    let rect = overlay_rect(width, height);
    if rect.width < 4 || rect.height < 4 {
        return None;
    }
    let inner = crate::ui::inner(rect);
    if inner.width == 0 || inner.height == 0 {
        return None;
    }
    let mut y = inner.y;
    if tabs > 1 {
        y += 1;
    }
    y += 1;
    let footer_y = inner.y + inner.height.saturating_sub(1);
    let grid_height = footer_y.saturating_sub(y);
    let grid = Rect::new(inner.x, y, inner.width, grid_height);
    Some(PickerGeometry { rect, inner, grid })
}

fn layout_metrics(width: u16, height: u16, tabs: usize) -> (usize, usize) {
    let inner = crate::ui::inner(overlay_rect(width, height));
    let columns = (usize::from(inner.width) / CELL_WIDTH).max(1);
    let header = if tabs > 1 { 2usize } else { 1usize };
    let grid_rows = usize::from(inner.height)
        .saturating_sub(header + 1)
        .max(1);
    (columns, grid_rows)
}

fn wanted_query(tab: Tab, raw: &str) -> String {
    let trimmed = raw.trim();
    match tab {
        Tab::Emoji => trimmed.to_owned(),
        Tab::Gifs => {
            if trimmed.chars().nth(1).is_some() {
                trimmed.to_owned()
            } else {
                String::new()
            }
        }
        Tab::Stickers => trimmed.to_owned(),
    }
}

pub(crate) fn custom_from_item(item: CatalogItem) -> emoji::Custom {
    // A Unicode favorite has no file. Wrapping it as `:glyph:` would draw a blank tile.
    let glyph = item.file.is_none() && !item.name.starts_with(':') && !item.id.starts_with("emoji:");
    emoji::Custom {
        name: if glyph || item.name.starts_with(':') {
            item.name
        } else {
            format!(":{}:", item.name)
        },
        id: if glyph { String::new() } else { item.id },
        file: item.file,
        pack: item.pack,
        animated: item.animated,
    }
}

fn emoji_page(customs: &mut Vec<emoji::Custom>, page: Vec<emoji::Custom>, more: bool) {
    if !more {
        *customs = page;
        return;
    }
    for custom in page {
        if !customs
            .iter()
            .any(|held| held.id == custom.id && held.name == custom.name)
        {
            customs.push(custom);
        }
    }
}

fn same_reaction_target(have: &Reaction, target: &str, display: &str) -> bool {
    have.emoji == target
        || have.emoji == display
        || have
            .file
            .as_ref()
            .is_some_and(|file| file.id == target)
        || (!target.starts_with(':')
            && !display.starts_with(':')
            && protocol::bare_emoji(&have.emoji) == protocol::bare_emoji(display))
}

fn selectable(message: &protocol::Message) -> bool {
    message.kind != MessageKind::System && !message.deleted
}

/// One clickable reaction chip on a laid-out reaction line, in display columns.
#[derive(Debug, Clone)]
pub(crate) struct ReactionChip {
    pub start: usize,
    pub end: usize,
    pub reaction: Reaction,
}

/// The line of reaction chips under a message, with the column ranges of each chip for clicks.
/// Mine are in brackets and bright so the picker's toggle-off is easy to find. A custom emoji
/// shows its `:name:` until media draws the picture.
pub(crate) fn reaction_line_with_chips(
    reactions: &[Reaction],
    width: usize,
) -> Option<(Line<'static>, Vec<ReactionChip>)> {
    if width == 0 || reactions.is_empty() {
        return None;
    }
    let indent = if width > 2 { "  " } else { "" };
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = text::display_width(indent);
    if !indent.is_empty() {
        spans.push(Span::raw(indent));
    }
    let mut any = false;
    let mut hit_chips = Vec::new();
    for reaction in reactions {
        let raw = if reaction.emoji.starts_with(':') {
            reaction.emoji.clone()
        } else {
            emoji::display(&reaction.emoji)
        };
        let glyph = if raw.is_empty() {
            reaction
                .file
                .as_ref()
                .map(|file| file.id.clone())
                .unwrap_or_default()
        } else {
            raw
        };
        if glyph.is_empty() {
            continue;
        }
        let mut chips: Vec<(String, bool)> = Vec::new();
        if reaction.count > 0 {
            chips.push((format!("{glyph} {}", reaction.count), reaction.mine));
        }
        if reaction.burst > 0 {
            chips.push((format!("✦{glyph} {}", reaction.burst), reaction.mine_burst));
        }
        for (chip, mine) in chips {
            let chip = if mine { format!("[{chip}]") } else { chip };
            let full = if any { format!("  {chip}") } else { chip };
            let remaining = width.saturating_sub(used);
            if remaining == 0 {
                break;
            }
            let full_width = text::display_width(&full);
            let shown = text::truncate(&full, remaining);
            let shown_width = text::display_width(&shown);
            let style = if mine {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            };
            let leading = if any { 2 } else { 0 };
            let chip_start = used + leading.min(shown_width);
            let chip_end = used + shown_width;
            if chip_end > chip_start {
                hit_chips.push(ReactionChip {
                    start: chip_start,
                    end: chip_end,
                    reaction: reaction.clone(),
                });
            }
            spans.push(Span::styled(shown, style));
            used += shown_width;
            any = true;
            if full_width > remaining || used >= width {
                break;
            }
        }
        if used >= width {
            break;
        }
    }
    any.then(|| (Line::from(spans), hit_chips))
}

#[allow(dead_code)]
pub fn reaction_line(reactions: &[Reaction], width: usize) -> Option<Line<'static>> {
    reaction_line_with_chips(reactions, width).map(|(line, _)| line)
}

impl Picker {
    fn open(setup: Setup, width: u16, height: u16) -> (Picker, Vec<AskPair>) {
        let tab = if setup.tabs.contains(&setup.open) {
            setup.open
        } else {
            Tab::Emoji
        };
        let (columns, grid_rows) = layout_metrics(width, height, setup.tabs.len());
        let mut picker = Picker {
            setup,
            tab,
            query: String::new(),
            customs: Vec::new(),
            recent: emoji::recent(),
            rows: Vec::new(),
            sections: Vec::new(),
            selected: None,
            emoji_scroll: 0,
            tone: emoji::tone(),
            custom_asked: false,
            custom_space: None,
            custom_token: None,
            custom_cursor: None,
            custom_loading: false,
            custom_failed: None,
            gifs: CatalogState::default(),
            stickers: CatalogState::default(),
            columns,
            grid_rows,
            pending: None,
        };
        let asks = picker.enter_tab(tab);
        (picker, asks)
    }

    fn custom_scope(&self) -> EmojiScope {
        self.setup
            .rules
            .as_ref()
            .map_or(self.setup.custom_scope, |rules| rules.custom)
    }

    fn custom_allowed(&self) -> bool {
        if let Some(rules) = &self.setup.rules {
            if rules.set == ReactionSet::Off {
                return false;
            }
        }
        self.custom_scope() != EmojiScope::None
    }

    fn tones_allowed(&self) -> bool {
        self.setup
            .rules
            .as_ref()
            .is_none_or(emoji::tones_allowed)
    }

    fn effective_custom_space(&self) -> Option<Key> {
        if self.custom_scope() == EmojiScope::Space {
            self.setup.space.clone()
        } else {
            None
        }
    }

    fn catalog_mut(&mut self, tab: Tab) -> &mut CatalogState {
        match tab {
            Tab::Emoji => &mut self.gifs,
            Tab::Gifs => &mut self.gifs,
            Tab::Stickers => &mut self.stickers,
        }
    }

    fn catalog(&self, tab: Tab) -> &CatalogState {
        match tab {
            Tab::Emoji => &self.gifs,
            Tab::Stickers => &self.stickers,
            _ => &self.gifs,
        }
    }

    fn enter_tab(&mut self, tab: Tab) -> Vec<AskPair> {
        if !self.setup.tabs.contains(&tab) {
            return Vec::new();
        }
        self.tab = tab;
        self.pending = None;
        self.query.clear();
        let mut asks = Vec::new();
        match tab {
            Tab::Emoji => {
                self.rebuild_emoji(false);
                if self.custom_allowed() && !self.custom_asked {
                    self.custom_asked = true;
                    self.custom_space = self.effective_custom_space();
                    asks.extend(self.start_custom_catalog());
                }
            }
            Tab::Gifs | Tab::Stickers => {
                let state = self.catalog_mut(tab);
                if !state.query.is_empty() || state.failed.is_some() {
                    state.invalidate();
                }
                if !state.loaded && !state.loading && state.token.is_none() {
                    let wanted = wanted_query(tab, &self.query);
                    asks.extend(self.start_catalog(tab, wanted));
                }
            }
        }
        asks
    }

    fn switch_tab(&mut self, forward: bool) -> Vec<AskPair> {
        if self.setup.tabs.len() < 2 {
            return Vec::new();
        }
        let at = self
            .setup
            .tabs
            .iter()
            .position(|tab| *tab == self.tab)
            .unwrap_or(0);
        let len = self.setup.tabs.len();
        let next = if forward {
            self.setup.tabs[(at + 1) % len]
        } else {
            self.setup.tabs[(at + len - 1) % len]
        };
        self.enter_tab(next)
    }

    fn start_custom_catalog(&mut self) -> Vec<AskPair> {
        let token = next_token();
        self.custom_token = Some(token);
        self.custom_loading = true;
        self.custom_failed = None;
        self.custom_cursor = None;
        self.custom_space = self.effective_custom_space();
        let space = self.custom_space.clone();
        vec![(
            Tag::Catalog {
                kind: CatalogKind::Emoji,
                token,
                append: false,
            },
            Request::Catalog {
                account: self.setup.account.clone(),
                kind: CatalogKind::Emoji,
                space,
                query: String::new(),
                cursor: None,
                refresh: false,
            },
        )]
    }

    fn next_custom_page(&mut self) -> Option<AskPair> {
        let cursor = self.custom_cursor.clone()?;
        let token = next_token();
        self.custom_token = Some(token);
        self.custom_loading = true;
        Some((
            Tag::Catalog {
                kind: CatalogKind::Emoji,
                token,
                append: true,
            },
            Request::Catalog {
                account: self.setup.account.clone(),
                kind: CatalogKind::Emoji,
                space: self.custom_space.clone(),
                query: String::new(),
                cursor: Some(cursor),
                refresh: false,
            },
        ))
    }

    fn start_catalog(&mut self, tab: Tab, wanted: String) -> Vec<AskPair> {
        let token = next_token();
        let state = self.catalog_mut(tab);
        state.token = Some(token);
        state.query = wanted.clone();
        state.items.clear();
        state.cursor = None;
        state.loading = true;
        state.loaded = false;
        state.failed = None;
        state.selected = 0;
        state.scroll = 0;
        let kind = tab.kind();
        vec![(
            Tag::Catalog {
                kind,
                token,
                append: false,
            },
            Request::Catalog {
                account: self.setup.account.clone(),
                kind,
                space: None,
                query: wanted,
                cursor: None,
                refresh: false,
            },
        )]
    }

    fn load_more(&mut self, tab: Tab) -> Vec<AskPair> {
        let state = self.catalog_mut(tab);
        if state.loading || state.token.is_some() || state.failed.is_some() {
            return Vec::new();
        }
        let Some(cursor) = state.cursor.clone() else {
            return Vec::new();
        };
        let query = state.query.clone();
        let token = next_token();
        state.token = Some(token);
        state.loading = true;
        let kind = tab.kind();
        vec![(
            Tag::Catalog {
                kind,
                token,
                append: true,
            },
            Request::Catalog {
                account: self.setup.account.clone(),
                kind,
                space: None,
                query,
                cursor: Some(cursor),
                refresh: false,
            },
        )]
    }

    fn restart_catalog_now(&mut self, tab: Tab) -> Vec<AskPair> {
        self.pending = None;
        let state = self.catalog_mut(tab);
        state.invalidate();
        let wanted = wanted_query(tab, &self.query);
        self.start_catalog(tab, wanted)
    }

    fn rebuild_emoji(&mut self, keep: bool) {
        let query = self.query.trim().to_owned();
        let columns = self.columns;
        let (rows, sections) = match (&self.setup.rules, query.is_empty()) {
            (None, true) => emoji::browse(columns, &self.recent, &self.customs),
            (None, false) => (
                emoji::search_rows(columns, &query, &self.recent, &self.customs),
                Vec::new(),
            ),
            (Some(rules), true) => {
                emoji::browse_for(columns, rules, &self.recent, &self.customs, self.tone)
            }
            (Some(rules), false) => (
                emoji::search_for(columns, rules, &query, &self.recent, &self.customs, self.tone),
                Vec::new(),
            ),
        };
        self.rows = rows;
        self.sections = sections;
        if !keep {
            self.selected = None;
        }
        self.fix_emoji_selection();
        self.ensure_emoji_scroll();
    }

    fn fix_emoji_selection(&mut self) {
        let valid = |rows: &[emoji::Row], selected: (usize, usize)| {
            matches!(rows.get(selected.0), Some(emoji::Row::Cells(cells)) if !cells.is_empty() && selected.1 < cells.len())
        };
        if self.selected.is_some_and(|sel| valid(&self.rows, sel)) {
            return;
        }
        self.selected = self
            .rows
            .iter()
            .position(|row| matches!(row, emoji::Row::Cells(cells) if !cells.is_empty()))
            .map(|row| (row, 0));
    }

    fn ensure_emoji_scroll(&mut self) {
        let Some((row, _)) = self.selected else {
            self.emoji_scroll = 0;
            return;
        };
        let max_start = self.rows.len().saturating_sub(self.grid_rows);
        let mut start = self.emoji_scroll.min(max_start);
        if row < start {
            start = row;
        }
        if row >= start + self.grid_rows {
            start = row + 1 - self.grid_rows;
        }
        self.emoji_scroll = start.min(max_start);
    }

    fn ensure_catalog_scroll(state: &mut CatalogState, grid_rows: usize) {
        if state.items.is_empty() {
            state.selected = 0;
            state.scroll = 0;
            return;
        }
        state.selected = state.selected.min(state.items.len() - 1);
        let max_start = state.items.len().saturating_sub(grid_rows);
        let mut start = state.scroll.min(max_start);
        if state.selected < start {
            start = state.selected;
        }
        if state.selected >= start + grid_rows {
            start = state.selected + 1 - grid_rows;
        }
        state.scroll = start.min(max_start);
    }

    fn selected_cell(&self) -> Option<emoji::Cell> {
        let (row, col) = self.selected?;
        match self.rows.get(row)? {
            emoji::Row::Cells(cells) => cells.get(col).cloned(),
            emoji::Row::Label(_) => None,
        }
    }

    fn cell_mine(&self, cell: &emoji::Cell) -> bool {
        match cell {
            emoji::Cell::Custom(ix) => self.customs.get(*ix as usize).is_some_and(|custom| {
                let target = emoji::reaction_text(custom);
                self.setup
                    .message_reactions
                    .iter()
                    .any(|have| have.mine && same_reaction_target(have, &target, &custom.name))
            }),
            _ => {
                let text = emoji::text_of(cell, self.tone, &self.customs);
                self.setup
                    .message_reactions
                    .iter()
                    .any(|have| have.mine && same_reaction_target(have, &text, &text))
            }
        }
    }

    fn move_emoji(&mut self, dx: isize, dy: isize) {
        let grid_rows: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, emoji::Row::Cells(cells) if !cells.is_empty()))
            .map(|(ix, _)| ix)
            .collect();
        if grid_rows.is_empty() {
            self.selected = None;
            return;
        }
        let Some((row, col)) = self.selected else {
            self.selected = Some((grid_rows[0], 0));
            self.ensure_emoji_scroll();
            return;
        };
        if dy != 0 {
            let pos = grid_rows.iter().position(|known| *known == row).unwrap_or(0);
            let next_pos = if dy < 0 {
                pos.saturating_sub(1)
            } else {
                (pos + 1).min(grid_rows.len() - 1)
            };
            let next_row = grid_rows[next_pos];
            let len = match &self.rows[next_row] {
                emoji::Row::Cells(cells) => cells.len(),
                emoji::Row::Label(_) => 1,
            };
            self.selected = Some((next_row, col.min(len.saturating_sub(1))));
        } else if dx != 0 {
            let len = match &self.rows[row] {
                emoji::Row::Cells(cells) => cells.len(),
                emoji::Row::Label(_) => 1,
            };
            let pos = grid_rows.iter().position(|known| *known == row).unwrap_or(0);
            if dx > 0 {
                if col + 1 < len {
                    self.selected = Some((row, col + 1));
                } else if let Some(&next_row) = grid_rows.get(pos + 1) {
                    self.selected = Some((next_row, 0));
                }
            } else if col > 0 {
                self.selected = Some((row, col - 1));
            } else if pos > 0 {
                let prev_row = grid_rows[pos - 1];
                let len = match &self.rows[prev_row] {
                    emoji::Row::Cells(cells) => cells.len(),
                    emoji::Row::Label(_) => 1,
                };
                self.selected = Some((prev_row, len.saturating_sub(1)));
            }
        }
        self.ensure_emoji_scroll();
    }

    fn emoji_section_step(&mut self, down: bool) {
        let labels: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, emoji::Row::Label(_)))
            .map(|(ix, _)| ix)
            .collect();
        let current = self.selected.map(|(row, _)| row).unwrap_or(0);
        let target_label = if down {
            labels.iter().copied().find(|label| *label > current)
        } else {
            labels.iter().copied().rev().find(|label| *label < current)
        };
        let row = target_label
            .and_then(|label| {
                (label + 1..self.rows.len())
                    .find(|ix| matches!(&self.rows[*ix], emoji::Row::Cells(cells) if !cells.is_empty()))
            })
            .or_else(|| {
                if down {
                    self.rows
                        .iter()
                        .rposition(|row| matches!(row, emoji::Row::Cells(cells) if !cells.is_empty()))
                } else {
                    self.rows
                        .iter()
                        .position(|row| matches!(row, emoji::Row::Cells(cells) if !cells.is_empty()))
                }
            });
        if let Some(row) = row {
            self.selected = Some((row, 0));
            self.ensure_emoji_scroll();
        }
    }

    fn move_emoji_edge(&mut self, last: bool) {
        let grid_rows: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches!(row, emoji::Row::Cells(cells) if !cells.is_empty()))
            .map(|(ix, _)| ix)
            .collect();
        let picked = if last {
            grid_rows.last()
        } else {
            grid_rows.first()
        };
        let Some(&row) = picked else {
            return;
        };
        let len = match &self.rows[row] {
            emoji::Row::Cells(cells) => cells.len(),
            emoji::Row::Label(_) => 1,
        };
        self.selected = Some((row, if last { len.saturating_sub(1) } else { 0 }));
        self.ensure_emoji_scroll();
    }

    fn move_catalog(&mut self, delta: isize) -> Vec<AskPair> {
        let grid_rows = self.grid_rows;
        let tab = self.tab;
        let state = self.catalog_mut(tab);
        if state.items.is_empty() {
            return Vec::new();
        }
        let len = state.items.len();
        let next = if delta >= 0 {
            state.selected.saturating_add(delta as usize).min(len - 1)
        } else {
            state.selected.saturating_sub(delta.unsigned_abs())
        };
        state.selected = next;
        Self::ensure_catalog_scroll(state, grid_rows);
        if state.selected + 2 >= len {
            self.load_more(tab)
        } else {
            Vec::new()
        }
    }

    fn catalog_edge(&mut self, last: bool) -> Vec<AskPair> {
        let grid_rows = self.grid_rows;
        let tab = self.tab;
        let state = self.catalog_mut(tab);
        if state.items.is_empty() {
            return Vec::new();
        }
        state.selected = if last { state.items.len() - 1 } else { 0 };
        Self::ensure_catalog_scroll(state, grid_rows);
        if last {
            self.load_more(tab)
        } else {
            Vec::new()
        }
    }

    fn query_changed(&mut self, now: Instant) {
        if self.tab == Tab::Emoji {
            self.rebuild_emoji(false);
            return;
        }
        let tab = self.tab;
        let wanted = wanted_query(tab, &self.query);
        let state = self.catalog_mut(tab);
        let settled = state.loaded || state.loading || state.token.is_some();
        if wanted == state.query && settled {
            self.pending = None;
            return;
        }
        state.invalidate();
        self.pending = Some((now + QUIET, tab));
    }

    fn on_timer(&mut self, now: Instant) -> InnerOutcome {
        let Some((at, tab)) = self.pending else {
            return InnerOutcome::default();
        };
        if at > now {
            return InnerOutcome::default();
        }
        self.pending = None;
        if self.tab != tab || !matches!(tab, Tab::Gifs | Tab::Stickers) {
            return InnerOutcome {
                dirty: true,
                ..InnerOutcome::default()
            };
        }
        let wanted = wanted_query(tab, &self.query);
        let asks = self.start_catalog(tab, wanted);
        InnerOutcome {
            dirty: true,
            asks,
            ..InnerOutcome::default()
        }
    }

    fn handle_key(&mut self, key: KeyEvent, now: Instant, width: u16, height: u16) -> InnerOutcome {
        if key.kind != KeyEventKind::Press {
            return InnerOutcome::default();
        }
        if width > 0 && height > 0 {
            self.resize(width, height);
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Char('t') => {
                    if self.tab == Tab::Emoji && self.tones_allowed() {
                        self.tone = (self.tone + 1) % emoji::TONES.len();
                        emoji::set_tone(self.tone);
                        self.rebuild_emoji(true);
                        return InnerOutcome {
                            dirty: true,
                            ..InnerOutcome::default()
                        };
                    }
                    return InnerOutcome {
                        dirty: true,
                        notice: Some(if self.tab == Tab::Emoji {
                            "Skin tones aren't available here.".to_owned()
                        } else {
                            "Skin tones are in the Emoji tab.".to_owned()
                        }),
                        ..InnerOutcome::default()
                    };
                }
                _ => return InnerOutcome::default(),
            }
        }
        match key.code {
            KeyCode::Esc => InnerOutcome {
                dirty: true,
                close: true,
                ..InnerOutcome::default()
            },
            KeyCode::Enter => self.choose(),
            KeyCode::Tab => {
                let asks = self.switch_tab(true);
                InnerOutcome {
                    dirty: true,
                    asks,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::BackTab => {
                let asks = self.switch_tab(false);
                InnerOutcome {
                    dirty: true,
                    asks,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::Backspace => {
                if self.query.pop().is_some() {
                    self.query_changed(now);
                    InnerOutcome {
                        dirty: true,
                        ..InnerOutcome::default()
                    }
                } else {
                    InnerOutcome::default()
                }
            }
            KeyCode::Char(c) if !c.is_control() => {
                self.query.push(c);
                self.query_changed(now);
                InnerOutcome {
                    dirty: true,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::Left if self.tab == Tab::Emoji => {
                self.move_emoji(-1, 0);
                InnerOutcome {
                    dirty: true,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::Right if self.tab == Tab::Emoji => {
                self.move_emoji(1, 0);
                InnerOutcome {
                    dirty: true,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::Up => {
                let asks = if self.tab == Tab::Emoji {
                    self.move_emoji(0, -1);
                    Vec::new()
                } else {
                    self.move_catalog(-1)
                };
                InnerOutcome {
                    dirty: true,
                    asks,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::Down => {
                let asks = if self.tab == Tab::Emoji {
                    self.move_emoji(0, 1);
                    Vec::new()
                } else {
                    self.move_catalog(1)
                };
                InnerOutcome {
                    dirty: true,
                    asks,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::PageUp => {
                if self.tab == Tab::Emoji {
                    self.emoji_section_step(false);
                } else {
                    let step = self.grid_rows.saturating_add(1) as isize;
                    let asks = self.move_catalog(-step);
                    return InnerOutcome {
                        dirty: true,
                        asks,
                        ..InnerOutcome::default()
                    };
                }
                InnerOutcome {
                    dirty: true,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::PageDown => {
                if self.tab == Tab::Emoji {
                    self.emoji_section_step(true);
                } else {
                    let step = self.grid_rows.saturating_add(1) as isize;
                    let asks = self.move_catalog(step);
                    return InnerOutcome {
                        dirty: true,
                        asks,
                        ..InnerOutcome::default()
                    };
                }
                InnerOutcome {
                    dirty: true,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::Home => {
                let asks = if self.tab == Tab::Emoji {
                    self.move_emoji_edge(false);
                    Vec::new()
                } else {
                    self.catalog_edge(false)
                };
                InnerOutcome {
                    dirty: true,
                    asks,
                    ..InnerOutcome::default()
                }
            }
            KeyCode::End => {
                let asks = if self.tab == Tab::Emoji {
                    self.move_emoji_edge(true);
                    Vec::new()
                } else {
                    self.catalog_edge(true)
                };
                InnerOutcome {
                    dirty: true,
                    asks,
                    ..InnerOutcome::default()
                }
            }
            _ => InnerOutcome::default(),
        }
    }

    fn choose(&mut self) -> InnerOutcome {
        if self.tab == Tab::Gifs && self.query.trim().chars().count() == 1 {
            return InnerOutcome::default();
        }
        match self.tab {
            Tab::Emoji => {
                let Some(cell) = self.selected_cell() else {
                    return InnerOutcome::default();
                };
                match cell {
                    emoji::Cell::Custom(ix) => {
                        let Some(custom) = self.customs.get(ix as usize).cloned() else {
                            return InnerOutcome::default();
                        };
                        emoji::used(&custom.name);
                        let picked = if custom.id.is_empty() {
                            Picked::Emoji(custom.name)
                        } else {
                            Picked::Custom {
                                name: custom.name,
                                id: custom.id,
                                animated: custom.animated,
                            }
                        };
                        InnerOutcome {
                            dirty: true,
                            picked: Some(picked),
                            close: true,
                            ..InnerOutcome::default()
                        }
                    }
                    other => {
                        let text = emoji::text_of(&other, self.tone, &self.customs);
                        if text.is_empty() {
                            return InnerOutcome::default();
                        }
                        emoji::used(&text);
                        InnerOutcome {
                            dirty: true,
                            picked: Some(Picked::Emoji(text)),
                            close: true,
                            ..InnerOutcome::default()
                        }
                    }
                }
            }
            Tab::Gifs | Tab::Stickers => {
                let item = self.catalog(self.tab).items.get(self.catalog(self.tab).selected).cloned();
                let Some(item) = item else {
                    return InnerOutcome::default();
                };
                if item.locked {
                    return InnerOutcome {
                        dirty: true,
                        notice: Some("That sticker is locked on this account.".to_owned()),
                        ..InnerOutcome::default()
                    };
                }
                if self.tab == Tab::Gifs {
                    if let Some(term) = item.id.strip_prefix("cat:") {
                        self.query = term.to_owned();
                        let asks = self.restart_catalog_now(Tab::Gifs);
                        return InnerOutcome {
                            dirty: true,
                            asks,
                            ..InnerOutcome::default()
                        };
                    }
                }
                let kind = self.tab.kind();
                InnerOutcome {
                    dirty: true,
                    picked: Some(Picked::Pick(Pick { kind, id: item.id })),
                    close: true,
                    ..InnerOutcome::default()
                }
            }
        }
    }

    /// Clicks a cell or list row in the picker, using the same geometry and selection as drawing.
    fn click_at(&mut self, col: u16, row: u16, width: u16, height: u16) -> InnerOutcome {
        let Some(geo) = picker_geometry(width, height, self.setup.tabs.len()) else {
            return InnerOutcome::default();
        };
        if !rect_has(geo.grid, col, row) {
            return InnerOutcome::default();
        }
        let offset = usize::from(row - geo.grid.y);
        let visible = usize::from(geo.grid.height);
        match self.tab {
            Tab::Emoji => {
                let start = self.emoji_scroll.min(self.rows.len().saturating_sub(visible));
                let row_index = start + offset;
                let col_index = usize::from(col - geo.grid.x) / CELL_WIDTH;
                let width_cells = match self.rows.get(row_index) {
                    Some(emoji::Row::Cells(cells)) => cells.len(),
                    _ => return InnerOutcome::default(),
                };
                if col_index >= width_cells {
                    return InnerOutcome::default();
                }
                self.selected = Some((row_index, col_index));
                self.choose()
            }
            Tab::Gifs | Tab::Stickers => {
                let state = self.catalog(self.tab);
                let start = state.scroll.min(state.items.len().saturating_sub(visible));
                let index = start + offset;
                if index >= state.items.len() {
                    return InnerOutcome::default();
                }
                self.catalog_mut(self.tab).selected = index;
                self.choose()
            }
        }
    }

    /// Scrolls the picker grid/list under the pointer without closing or choosing anything.
    fn wheel_at(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        delta: isize,
    ) -> InnerOutcome {
        let Some(geo) = picker_geometry(width, height, self.setup.tabs.len()) else {
            return InnerOutcome::default();
        };
        if !rect_has(geo.rect, col, row) {
            return InnerOutcome::default();
        }
        match self.tab {
            Tab::Emoji => {
                self.move_emoji(0, delta);
                InnerOutcome {
                    dirty: true,
                    ..InnerOutcome::default()
                }
            }
            Tab::Gifs | Tab::Stickers => {
                let asks = self.move_catalog(delta);
                InnerOutcome {
                    dirty: true,
                    asks,
                    ..InnerOutcome::default()
                }
            }
        }
    }

    fn resize(&mut self, width: u16, height: u16) {
        let (columns, rows) = layout_metrics(width, height, self.setup.tabs.len());
        if columns != self.columns {
            self.columns = columns;
            if self.tab == Tab::Emoji {
                self.rebuild_emoji(true);
            }
        }
        if rows != self.grid_rows {
            self.grid_rows = rows;
            match self.tab {
                Tab::Emoji => self.ensure_emoji_scroll(),
                Tab::Gifs => Self::ensure_catalog_scroll(&mut self.gifs, self.grid_rows),
                Tab::Stickers => {
                    Self::ensure_catalog_scroll(&mut self.stickers, self.grid_rows)
                }
            }
        }
    }

    fn set_rules(&mut self, rules: Option<ReactionRules>) -> Vec<AskPair> {
        let Some(rules) = rules else {
            return Vec::new();
        };
        if !emoji::tones_allowed(&rules) {
            self.tone = 0;
        }
        let new_space = if rules.custom == EmojiScope::Space {
            self.setup.space.clone()
        } else {
            None
        };
        let space_changed = self.custom_space != new_space;
        self.setup.rules = Some(rules);
        if space_changed && self.custom_asked {
            self.custom_asked = false;
            self.custom_token = None;
            self.custom_loading = false;
            self.custom_cursor = None;
            self.custom_failed = None;
            self.customs.clear();
            self.custom_space = new_space;
        }
        let mut asks = Vec::new();
        if self.tab == Tab::Emoji && self.custom_allowed() && !self.custom_asked {
            self.custom_asked = true;
            asks.extend(self.start_custom_catalog());
        }
        if self.tab == Tab::Emoji {
            self.rebuild_emoji(true);
        }
        asks
    }

    fn catalog_answer(
        &mut self,
        kind: CatalogKind,
        token: u64,
        append: bool,
        items: Vec<CatalogItem>,
        cursor: Option<String>,
    ) -> InnerOutcome {
        match kind {
            CatalogKind::Emoji => {
                if self.custom_token != Some(token) {
                    return InnerOutcome::default();
                }
                self.custom_token = None;
                self.custom_loading = false;
                self.custom_cursor = cursor;
                let page: Vec<emoji::Custom> = items.into_iter().map(custom_from_item).collect();
                emoji_page(&mut self.customs, page, append);
                let mut asks = Vec::new();
                if self.custom_cursor.is_some() {
                    if let Some(ask) = self.next_custom_page() {
                        asks.push(ask);
                    }
                }
                if self.tab == Tab::Emoji {
                    self.rebuild_emoji(true);
                }
                InnerOutcome {
                    dirty: true,
                    asks,
                    ..InnerOutcome::default()
                }
            }
            CatalogKind::Gifs => self.catalog_answered(Tab::Gifs, token, append, items, cursor),
            CatalogKind::Stickers => {
                self.catalog_answered(Tab::Stickers, token, append, items, cursor)
            }
        }
    }

    fn catalog_answered(
        &mut self,
        tab: Tab,
        token: u64,
        append: bool,
        items: Vec<CatalogItem>,
        cursor: Option<String>,
    ) -> InnerOutcome {
        let grid_rows = self.grid_rows;
        let state = self.catalog_mut(tab);
        if state.token != Some(token) {
            return InnerOutcome::default();
        }
        state.token = None;
        state.loading = false;
        state.failed = None;
        state.loaded = true;
        if !append {
            state.items.clear();
            state.selected = 0;
            state.scroll = 0;
        }
        for item in items {
            if !state.items.iter().any(|known| known.id == item.id) {
                state.items.push(item);
            }
        }
        state.cursor = cursor;
        if state.items.is_empty() {
            state.selected = 0;
            state.scroll = 0;
        } else {
            state.selected = state.selected.min(state.items.len() - 1);
        }
        let need_more = state.items.is_empty() && state.cursor.is_some();
        Self::ensure_catalog_scroll(state, grid_rows);
        let asks = if need_more && self.tab == tab {
            self.load_more(tab)
        } else {
            Vec::new()
        };
        InnerOutcome {
            dirty: true,
            asks,
            ..InnerOutcome::default()
        }
    }

    fn catalog_failed(&mut self, kind: CatalogKind, token: u64, words: String) -> bool {
        match kind {
            CatalogKind::Emoji => {
                if self.custom_token != Some(token) {
                    return false;
                }
                self.custom_token = None;
                self.custom_loading = false;
                self.custom_failed = Some(words);
                true
            }
            CatalogKind::Gifs | CatalogKind::Stickers => {
                let tab = if kind == CatalogKind::Gifs {
                    Tab::Gifs
                } else {
                    Tab::Stickers
                };
                let state = self.catalog_mut(tab);
                if state.token != Some(token) {
                    return false;
                }
                state.token = None;
                state.loading = false;
                state.failed = Some(words);
                true
            }
        }
    }

    fn footer_words(&self) -> String {
        match self.tab {
            Tab::Emoji => {
                let mut parts: Vec<String> = Vec::new();
                if let Some(cell) = self.selected_cell() {
                    let name = emoji::name_of(&cell, &self.customs);
                    if !name.is_empty() {
                        parts.push(name);
                    }
                    if let emoji::Cell::Custom(ix) = &cell {
                        if let Some(custom) = self.customs.get(*ix as usize) {
                            if !custom.pack.is_empty() {
                                parts.push(custom.pack.clone());
                            }
                        }
                    }
                    if matches!(self.setup.purpose, Purpose::Reaction { .. }) && self.cell_mine(&cell)
                    {
                        parts.push("mine · Enter removes".to_owned());
                    }
                } else if self
                    .setup
                    .rules
                    .as_ref()
                    .is_some_and(|rules| rules.set == ReactionSet::Only)
                {
                    parts.push("Only the reactions allowed here".to_owned());
                } else if self.rows.is_empty() {
                    parts.push("No emoji match".to_owned());
                }
                if self.custom_loading {
                    parts.push("Loading custom emoji…".to_owned());
                }
                if let Some(why) = &self.custom_failed {
                    parts.push(why.clone());
                }
                if self.tones_allowed() {
                    let hand =
                        emoji::toned(&table::EMOJI[emoji::find("✋").unwrap_or(0)], self.tone);
                    parts.push(format!("Ctrl+T tone {hand}"));
                }
                parts.join("  ·  ")
            }
            _ => {
                let state = self.catalog(self.tab);
                let mut parts: Vec<String> = Vec::new();
                if let Some(item) = state.items.get(state.selected) {
                    let name = if item.name.is_empty() {
                        &item.id
                    } else {
                        &item.name
                    };
                    if !name.is_empty() {
                        parts.push(name.clone());
                    }
                }
                if self.tab == Tab::Gifs && self.query.trim().chars().count() == 1 {
                    parts.push("Type at least two letters to search".to_owned());
                }
                if let Some(why) = &state.failed {
                    parts.push(why.clone());
                } else if state.loading
                    || state.token.is_some()
                    || self.pending.is_some_and(|(_, tab)| tab == self.tab)
                {
                    parts.push(format!("Loading {}…", self.tab.label()));
                } else if state.cursor.is_some() {
                    parts.push("↓ more".to_owned());
                }
                if parts.is_empty() {
                    parts.push(self.tab.label().to_owned());
                }
                parts.join("  ·  ")
            }
        }
    }

    fn title_line(&self) -> Line<'static> {
        let label = match &self.setup.purpose {
            Purpose::Reaction { .. } => " React with emoji ".to_owned(),
            Purpose::Composer => match self.tab {
                Tab::Emoji => " Emoji ".to_owned(),
                Tab::Gifs => " GIFs ".to_owned(),
                Tab::Stickers => " Stickers ".to_owned(),
            },
        };
        Line::from(Span::styled(
            label,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
    }

    fn search_line(&self) -> String {
        if !self.query.is_empty() {
            return format!("Search: {}▏", self.query);
        }
        let placeholder = match (self.tab, self.setup.network) {
            (Tab::Emoji, _) => "type to search emoji",
            (Tab::Gifs, network) => match network {
                Network::Telegram => "type 2+ letters (searches @gif)",
                _ => "type 2+ letters to search GIFs",
            },
            (Tab::Stickers, _) => "type to search stickers",
        };
        format!("Search: {placeholder}")
    }

    fn draw_emoji_grid(&self, frame: &mut Frame, app: &App, area: Rect) {
        let width = usize::from(area.width);
        if self.rows.is_empty() {
            let words = if self.setup.rules.as_ref().is_some_and(|rules| rules.set == ReactionSet::Off) {
                self.setup
                    .rules
                    .as_ref()
                    .map(|rules| {
                        if rules.why.is_empty() {
                            "Reactions are turned off here.".to_owned()
                        } else {
                            rules.why.clone()
                        }
                    })
                    .unwrap_or_default()
            } else if !self.query.trim().is_empty() {
                format!("No emoji for “{}”.", self.query.trim())
            } else {
                "No emoji.".to_owned()
            };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    text::truncate(&words, width),
                    Style::default().fg(Color::DarkGray),
                )),
                Rect::new(area.x, area.y, area.width, 1),
            );
            return;
        }
        let visible = usize::from(area.height);
        let start = self.emoji_scroll.min(self.rows.len().saturating_sub(visible));
        for (offset, row) in self.rows.iter().skip(start).take(visible).enumerate() {
            let y = area.y + offset as u16;
            match row {
                emoji::Row::Label(label) => {
                    frame.render_widget(
                        Paragraph::new(Span::styled(
                            text::truncate(label, width),
                            Style::default()
                                .fg(Color::DarkGray)
                                .add_modifier(Modifier::BOLD),
                        )),
                        Rect::new(area.x, y, area.width, 1),
                    );
                }
                emoji::Row::Cells(cells) => {
                    let row_index = start + offset;
                    let mut spans = Vec::new();
                    let mut pictures: Vec<(Rect, &crate::media::Prepared)> = Vec::new();
                    for (col, cell) in cells.iter().enumerate() {
                        let picture = match cell {
                            emoji::Cell::Custom(ix) => self
                                .customs
                                .get(*ix as usize)
                                .and_then(|custom| custom.file.as_ref())
                                .and_then(|file| {
                                    app.media.get(
                                        &self.setup.account,
                                        &file.id,
                                        crate::media::EMOJI_COLS,
                                        crate::media::EMOJI_ROWS,
                                    )
                                }),
                            _ => None,
                        };
                        let (raw, shown, used) = if picture.is_some() {
                            (String::new(), String::new(), 0)
                        } else {
                            let raw = emoji::text_of(cell, self.tone, &self.customs);
                            let shown = text::truncate(&raw, CELL_WIDTH.saturating_sub(1));
                            let used = text::display_width(&shown);
                            (raw, shown, used)
                        };
                        let _ = raw;
                        let padded = format!(
                            "{shown}{}",
                            " ".repeat(CELL_WIDTH.saturating_sub(used))
                        );
                        let selected = self.selected == Some((row_index, col));
                        let style = if selected {
                            Style::default()
                                .fg(Color::Black)
                                .bg(Color::Cyan)
                                .add_modifier(Modifier::BOLD)
                        } else if matches!(cell, emoji::Cell::Custom(_)) {
                            Style::default().fg(Color::Magenta)
                        } else {
                            Style::default()
                        };
                        spans.push(Span::styled(padded, style));
                        if let Some(prepared) = picture {
                            let x = area.x + (col as u16) * CELL_WIDTH as u16;
                            if x.saturating_add(crate::media::EMOJI_COLS) <= area.right() {
                                pictures.push((
                                    Rect::new(
                                        x,
                                        y,
                                        crate::media::EMOJI_COLS,
                                        crate::media::EMOJI_ROWS,
                                    ),
                                    prepared,
                                ));
                            }
                        }
                    }
                    frame.render_widget(
                        Paragraph::new(Line::from(spans)),
                        Rect::new(area.x, y, area.width, 1),
                    );
                    let buf = frame.buffer_mut();
                    for (rect, prepared) in pictures {
                        prepared.draw_full(rect, buf);
                    }
                }
            }
        }
    }

    fn draw_catalog_list(&self, frame: &mut Frame, app: &App, area: Rect) {
        let width = usize::from(area.width);
        let state = self.catalog(self.tab);
        if state.items.is_empty() {
            if let Some(why) = &state.failed {
                let words = format!("Couldn't load {}: {why}", self.tab.label());
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        text::truncate(&words, width),
                        Style::default().fg(Color::LightRed),
                    )),
                    Rect::new(area.x, area.y, area.width, 1),
                );
                return;
            }
            let words = if state.loading || state.token.is_some() || self.pending.is_some() {
                format!("Loading {}…", self.tab.label())
            } else if !state.query.is_empty() {
                format!("No {} for “{}”.", self.tab.label(), state.query)
            } else {
                format!("No {} yet.", self.tab.label())
            };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    text::truncate(&words, width),
                    Style::default().fg(Color::DarkGray),
                )),
                Rect::new(area.x, area.y, area.width, 1),
            );
            return;
        }
        let visible = usize::from(area.height);
        let start = state.scroll.min(state.items.len().saturating_sub(visible));
        for (offset, (index, item)) in state
            .items
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .enumerate()
        {
            let y = area.y + offset as u16;
            let selected = index == state.selected;
            let picture = item
                .file
                .as_ref()
                .and_then(|file| {
                    app.media.get(
                        &self.setup.account,
                        &file.id,
                        crate::media::EMOJI_COLS,
                        crate::media::EMOJI_ROWS,
                    )
                });
            let name = if item.name.is_empty() {
                item.id.clone()
            } else {
                item.name.clone()
            };
            let mut words = format!(" {name}");
            if !item.pack.is_empty() {
                words.push_str("  ·  ");
                words.push_str(&item.pack);
            }
            if item.locked {
                words.push_str("  [locked]");
            }
            let (text_x, text_width) = if picture.is_some() {
                (area.x.saturating_add(crate::media::EMOJI_COLS), width.saturating_sub(usize::from(crate::media::EMOJI_COLS)))
            } else {
                (area.x, width)
            };
            let shown = text::truncate(&words, text_width);
            let pad = text_width.saturating_sub(text::display_width(&shown));
            let padded = format!("{shown}{}", " ".repeat(pad));
            let style = if selected {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            frame.render_widget(
                Paragraph::new(Span::styled(padded, style)),
                Rect::new(text_x, y, text_width as u16, 1),
            );
            if let Some(prepared) = picture {
                prepared.draw_full(
                    Rect::new(
                        area.x,
                        y,
                        crate::media::EMOJI_COLS,
                        crate::media::EMOJI_ROWS,
                    ),
                    frame.buffer_mut(),
                );
            }
        }
    }
}

/// Draws the picker overlay when one is open.
pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let Some(picker) = app.picker.picker.as_ref() else {
        return;
    };
    let Some(geo) = picker_geometry(area.width, area.height, picker.setup.tabs.len()) else {
        return;
    };
    let rect = geo.rect;
    let inner = geo.inner;
    frame.render_widget(Clear, rect);
    let block = Block::bordered().title(picker.title_line());
    frame.render_widget(block, rect);
    let width = usize::from(inner.width);
    let mut y = inner.y;
    if picker.setup.tabs.len() > 1 {
        let mut spans = Vec::new();
        for (ix, tab) in picker.setup.tabs.iter().enumerate() {
            if ix > 0 {
                spans.push(Span::raw("  "));
            }
            let style = if *tab == picker.tab {
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            };
            spans.push(Span::styled(format!(" {} ", tab.label()), style));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)),
            Rect::new(inner.x, y, inner.width, 1),
        );
        y += 1;
    }
    let search = picker.search_line();
    let search_style = if picker.query.is_empty() {
        Style::default().fg(Color::DarkGray)
    } else {
        Style::default().fg(Color::Yellow)
    };
    frame.render_widget(
        Paragraph::new(Span::styled(text::truncate(&search, width), search_style)),
        Rect::new(inner.x, y, inner.width, 1),
    );
    let footer_y = inner.y + inner.height.saturating_sub(1);
    if geo.grid.height > 0 {
        match picker.tab {
            Tab::Emoji => picker.draw_emoji_grid(frame, app, geo.grid),
            Tab::Gifs | Tab::Stickers => picker.draw_catalog_list(frame, app, geo.grid),
        }
    }
    let footer = picker.footer_words();
    frame.render_widget(
        Paragraph::new(Span::styled(
            text::truncate(&footer, width),
            Style::default().fg(Color::Gray),
        )),
        Rect::new(inner.x, footer_y, inner.width, 1),
    );
}

fn message_dims(app: &App) -> Option<(usize, usize)> {
    let panes = crate::ui::panes_for(app);
    if panes.too_small {
        return None;
    }
    let rect = match app.effective_focus_pane() {
        crate::app::FocusPane::Conversation => panes.messages,
        crate::app::FocusPane::Thread => panes.thread_messages,
    };
    let inner = crate::ui::inner(rect);
    (inner.width > 0 && inner.height > 0).then_some((usize::from(inner.width), usize::from(inner.height)))
}

fn reveal_message(app: &mut App, index: usize) {
    let Some((width, height)) = message_dims(app) else {
        return;
    };
    let Some(key) = app.active_key() else {
        return;
    };
    let now = unix_now();
    let laid = {
        let Some(pane) = app.pane_for_key(&key) else {
            return;
        };
        let opts = crate::ui::messages::LayoutOptions {
            show_spoilers: app.show_spoilers,
            media: Some(&app.media),
            account: Some(pane.key.account()),
        };
        crate::ui::messages::layout_pane_with(pane, width, now, &opts)
    };
    let Some(open) = app.pane_for_key_mut(&key) else {
        return;
    };
    let total = laid.lines.len();
    let Some(first) = laid.line_messages.iter().position(|at| *at == Some(index)) else {
        return;
    };
    let last = laid
        .line_messages
        .iter()
        .rposition(|at| *at == Some(index))
        .unwrap_or(first);
    let max_offset = total.saturating_sub(height);
    let offset = open.offset_from_bottom.min(max_offset);
    let end = total.saturating_sub(offset);
    let start = end.saturating_sub(height);
    if first < start {
        let desired_start = first;
        open.offset_from_bottom = total
            .saturating_sub(desired_start + height)
            .min(max_offset);
    } else if last >= end {
        let desired_end = (last + 1).min(total);
        open.offset_from_bottom = total.saturating_sub(desired_end).min(max_offset);
    }
}

#[derive(Debug, Clone)]
struct SelectedMessage {
    conversation: Key,
    message_id: String,
}

/// Reaction and picker state owned by `App`.
#[derive(Debug, Default)]
pub struct PickerState {
    picker: Option<Picker>,
    rules: HashMap<Key, ReactionRules>,
    selected: Option<SelectedMessage>,
    /// A pick made in a composer picker, for the composer to take.
    composer_choice: Option<Picked>,
}

impl PickerState {
    pub fn is_open(&self) -> bool {
        self.picker.is_some()
    }

    /// Closes the picker without picking anything.
    pub fn close(&mut self) {
        self.picker = None;
        self.composer_choice = None;
    }

    pub fn hint(&self) -> &'static str {
        "type search  arrows move  Enter pick  Tab tabs  Ctrl+T tone  Ctrl+K palette  Esc close"
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    /// Clears the selection only when it points at this message.
    pub fn clear_selection_of(&mut self, message_id: &str) {
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| selected.message_id == message_id)
        {
            self.selected = None;
        }
    }

    pub fn selected_message_id(&self, conversation: &Key) -> Option<&str> {
        self.selected
            .as_ref()
            .filter(|selected| selected.conversation == *conversation)
            .map(|selected| selected.message_id.as_str())
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.picker.as_ref().and_then(|picker| picker.pending.map(|(at, _)| at))
    }

    fn settle(&mut self, inner: InnerOutcome) -> PickerOutcome {
        let mut outcome = PickerOutcome {
            dirty: inner.dirty,
            asks: inner.asks,
            react: None,
            notice: inner.notice,
        };
        if !inner.close {
            return outcome;
        }
        let purpose = self.picker.as_ref().map(|picker| picker.setup.purpose.clone());
        if let Some(picked) = inner.picked {
            match purpose {
                Some(Purpose::Reaction { message_id, .. }) => {
                    outcome.react = Some((message_id, picked));
                }
                Some(Purpose::Composer) => {
                    self.composer_choice = Some(picked);
                }
                None => {}
            }
        }
        self.picker = None;
        outcome
    }

    pub fn on_key(
        &mut self,
        key: KeyEvent,
        now: Instant,
        width: u16,
        height: u16,
    ) -> PickerOutcome {
        let inner = {
            let Some(picker) = self.picker.as_mut() else {
                return PickerOutcome::default();
            };
            picker.handle_key(key, now, width, height)
        };
        self.settle(inner)
    }

    pub fn click(&mut self, col: u16, row: u16, width: u16, height: u16) -> PickerOutcome {
        let inner = {
            let Some(picker) = self.picker.as_mut() else {
                return PickerOutcome::default();
            };
            picker.click_at(col, row, width, height)
        };
        self.settle(inner)
    }

    pub fn wheel(
        &mut self,
        col: u16,
        row: u16,
        width: u16,
        height: u16,
        delta: isize,
    ) -> PickerOutcome {
        let inner = {
            let Some(picker) = self.picker.as_mut() else {
                return PickerOutcome::default();
            };
            picker.wheel_at(col, row, width, height, delta)
        };
        PickerOutcome {
            dirty: inner.dirty,
            asks: inner.asks,
            react: None,
            notice: inner.notice,
        }
    }

    pub fn overlay_contains(&self, col: u16, row: u16, width: u16, height: u16) -> bool {
        let Some(picker) = self.picker.as_ref() else {
            return false;
        };
        picker_geometry(width, height, picker.setup.tabs.len())
            .is_some_and(|geo| rect_has(geo.rect, col, row))
    }

    /// Follows a selected pending row to its settled message id after a merge.
    pub fn remap_selected_message(
        &mut self,
        conversation: &Key,
        replaced: &HashMap<String, String>,
    ) {
        if let Some(selected) = &mut self.selected {
            if selected.conversation == *conversation {
                if let Some(new_id) = replaced.get(&selected.message_id) {
                    selected.message_id = new_id.clone();
                }
            }
        }
    }

    pub fn select_message(&mut self, conversation: &Key, message_id: String) -> bool {
        let changed = self.selected.as_ref().is_none_or(|selected| {
            selected.conversation != *conversation || selected.message_id != message_id
        });
        self.selected = Some(SelectedMessage {
            conversation: conversation.clone(),
            message_id,
        });
        changed
    }

    pub fn on_timer(&mut self, now: Instant) -> PickerOutcome {
        let Some(picker) = self.picker.as_mut() else {
            return PickerOutcome::default();
        };
        let outcome = picker.on_timer(now);
        PickerOutcome {
            dirty: outcome.dirty,
            asks: outcome.asks,
            react: None,
            notice: outcome.notice,
        }
    }

    pub fn on_resize(&mut self, width: u16, height: u16) {
        if let Some(picker) = self.picker.as_mut() {
            picker.resize(width, height);
        }
    }

    #[allow(dead_code)]
    pub fn take_composer_choice(&mut self) -> Option<Picked> {
        self.composer_choice.take()
    }

    pub fn set_rules(&mut self, conversation: Key, rules: ReactionRules) -> Vec<AskPair> {
        self.rules.insert(conversation.clone(), rules.clone());
        if let Some(picker) = self.picker.as_mut() {
            let matches = match &picker.setup.purpose {
                Purpose::Reaction { conversation: open, .. } => *open == conversation,
                Purpose::Composer => false,
            };
            if matches {
                return picker.set_rules(Some(rules));
            }
        }
        Vec::new()
    }

    /// The pictures the open picker can show right now, for fetching and decoding.
    pub fn visible_files(&self, width: u16, height: u16) -> Vec<(protocol::MediaFile, u16, u16, bool)> {
        let Some(picker) = self.picker.as_ref() else {
            return Vec::new();
        };
        let (_, visible) = layout_metrics(width, height, picker.setup.tabs.len());
        let mut files = Vec::new();
        match picker.tab {
            Tab::Emoji => {
                let start = picker.emoji_scroll.min(picker.rows.len().saturating_sub(visible));
                for row in picker.rows.iter().skip(start).take(visible) {
                    if let emoji::Row::Cells(cells) = row {
                        for cell in cells {
                            if let emoji::Cell::Custom(ix) = cell {
                                if let Some(custom) = picker.customs.get(*ix as usize) {
                                    if let Some(file) = &custom.file {
                                        files.push((
                                            file.clone(),
                                            crate::media::EMOJI_COLS,
                                            crate::media::EMOJI_ROWS,
                                            custom.animated,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            Tab::Gifs | Tab::Stickers => {
                let state = picker.catalog(picker.tab);
                let start = state.scroll.min(state.items.len().saturating_sub(visible));
                for item in state.items.iter().skip(start).take(visible) {
                    if let Some(file) = &item.file {
                        files.push((
                            file.clone(),
                            crate::media::EMOJI_COLS,
                            crate::media::EMOJI_ROWS,
                            item.animated,
                        ));
                    }
                }
            }
        }
        files
    }

    pub fn forget_rules(&mut self, conversation: &Key) {
        self.rules.remove(conversation);
    }

    pub fn catalog_answer(
        &mut self,
        kind: CatalogKind,
        token: u64,
        append: bool,
        items: Vec<CatalogItem>,
        cursor: Option<String>,
    ) -> PickerOutcome {
        let Some(picker) = self.picker.as_mut() else {
            return PickerOutcome::default();
        };
        let outcome = picker.catalog_answer(kind, token, append, items, cursor);
        PickerOutcome {
            dirty: outcome.dirty,
            asks: outcome.asks,
            react: None,
            notice: outcome.notice,
        }
    }

    pub fn catalog_failed(&mut self, kind: CatalogKind, token: u64, words: String) -> bool {
        self.picker
            .as_mut()
            .is_some_and(|picker| picker.catalog_failed(kind, token, words))
    }
}

/// Moves the selected message in the open conversation and scrolls it into view.
pub fn move_message_selection(app: &mut App, delta: isize) -> bool {
    let Some(open) = app.active_pane() else {
        return false;
    };
    let display = crate::ui::messages::display_messages(open);
    let ids: Vec<(String, usize)> = display
        .iter()
        .enumerate()
        .filter(|(_, message)| selectable(message))
        .map(|(index, message)| (message.id.clone(), index))
        .collect();
    if ids.is_empty() {
        return false;
    }
    let key = open.key.clone();
    let current = app
        .picker
        .selected
        .as_ref()
        .filter(|selected| selected.conversation == key)
        .and_then(|selected| ids.iter().position(|(id, _)| id == &selected.message_id));
    let next = match (current, delta) {
        (None, _) => ids.len() - 1,
        (Some(pos), delta) if delta < 0 => pos.saturating_sub(delta.unsigned_abs()),
        (Some(pos), delta) => pos.saturating_add(delta as usize).min(ids.len() - 1),
    };
    let (message_id, index) = ids[next].clone();
    let changed = app
        .picker
        .selected
        .as_ref()
        .is_none_or(|selected| selected.conversation != key || selected.message_id != message_id);
    app.picker.selected = Some(SelectedMessage {
        conversation: key,
        message_id,
    });
    reveal_message(app, index);
    changed
}

/// Opens the reaction picker for the selected message (the newest when none is selected).
pub fn open_for_reactions(app: &mut App) -> bool {
    let (key, message, index, space, rules) = {
        let Some(open) = app.active_pane() else {
            return false;
        };
        if !open.loaded && open.root.is_none() {
            app.notice = Some("Messages are still loading.".to_owned());
            return false;
        }
        if !open.row.joined {
            app.notice = Some("Preview only — join this channel before reacting.".to_owned());
            return false;
        }
        let key = open.key.clone();
        let display = crate::ui::messages::display_messages(open);
        let selectable_indices: Vec<usize> = display
            .iter()
            .enumerate()
            .filter(|(_, message)| selectable(message))
            .map(|(index, _)| index)
            .collect();
        let selected_index = app
            .picker
            .selected
            .as_ref()
            .filter(|selected| selected.conversation == key)
            .and_then(|selected| {
                display
                    .iter()
                    .position(|message| message.id == selected.message_id && selectable(message))
            })
            .or_else(|| selectable_indices.last().copied());
        let Some(index) = selected_index else {
            app.notice = Some("Select a message to react to.".to_owned());
            return false;
        };
        let space = open
            .row
            .space
            .as_ref()
            .map(|space| Key {
                id: space.clone(),
                ..key.clone()
            });
        let rules = app.picker.rules.get(&key).cloned();
        (key, display[index].clone(), index, space, rules)
    };
    if let Some(rules) = &rules {
        if rules.set == ReactionSet::Off {
            app.notice = Some(if rules.why.is_empty() {
                "Reactions are turned off here.".to_owned()
            } else {
                rules.why.clone()
            });
            app.picker.selected = Some(SelectedMessage {
                conversation: key,
                message_id: message.id.clone(),
            });
            return true;
        }
    }
    let account = key.account();
    let capabilities = app
        .accounts
        .iter()
        .find(|status| status.key == account)
        .map(|status| status.can)
        .unwrap_or_default();
    app.picker.selected = Some(SelectedMessage {
        conversation: key.clone(),
        message_id: message.id.clone(),
    });
    reveal_message(app, index);
    emoji::set_account(Some(&account));
    let setup = Setup {
        account,
        network: key.network,
        space,
        purpose: Purpose::Reaction {
            conversation: key,
            message_id: message.id.clone(),
        },
        rules,
        tabs: vec![Tab::Emoji],
        open: Tab::Emoji,
        custom_scope: capabilities.custom_emoji,
        message_reactions: message.reactions,
    };
    let (picker, asks) = Picker::open(setup, app.width, app.height);
    for (tag, request) in asks {
        app.queue(tag, request);
    }
    app.picker.picker = Some(picker);
    true
}

/// Opens the emoji, sticker and GIF picker for the composer.
pub fn open_for_composer(app: &mut App) -> bool {
    let Some(open) = app.active_pane() else {
        app.notice = Some("Open a conversation first.".to_owned());
        return false;
    };
    if !open.row.joined {
        app.notice = Some("Preview only — join this channel before writing.".to_owned());
        return false;
    }
    let key = open.key.clone();
    let account = key.account();
    let capabilities = app
        .accounts
        .iter()
        .find(|status| status.key == account)
        .map(|status| status.can)
        .unwrap_or_default();
    let mut tabs = vec![Tab::Emoji];
    if capabilities.gifs {
        tabs.push(Tab::Gifs);
    }
    if capabilities.stickers {
        tabs.push(Tab::Stickers);
    }
    let space = open
        .row
        .space
        .as_ref()
        .map(|space| Key {
            id: space.clone(),
            ..key.clone()
        });
    emoji::set_account(Some(&account));
    let setup = Setup {
        account,
        network: key.network,
        space,
        purpose: Purpose::Composer,
        rules: None,
        tabs,
        open: Tab::Emoji,
        custom_scope: capabilities.custom_emoji,
        message_reactions: Vec::new(),
    };
    let (picker, asks) = Picker::open(setup, app.width, app.height);
    for (tag, request) in asks {
        app.queue(tag, request);
    }
    app.picker.picker = Some(picker);
    true
}

/// Sends the reaction chosen with Enter in the reaction picker, toggling mine off when the
/// message already carries it.
pub fn apply_reaction_choice(app: &mut App, message_id: &str, picked: Picked) -> bool {
    let Some(open) = app.active_pane() else {
        return false;
    };
    if !open.row.joined {
        app.notice = Some("Preview only — join this channel before reacting.".to_owned());
        return true;
    }
    let conversation = open.key.clone();
    let display = crate::ui::messages::display_messages(open);
    let Some(message) = display
        .iter()
        .find(|message| message.id == message_id)
        .map(|message| (*message).clone())
    else {
        app.notice = Some("That message is gone.".to_owned());
        return true;
    };
    let (display, target) = match picked {
        Picked::Emoji(text) => (text.clone(), text),
        Picked::Custom { name, id, .. } => {
            let target = if id.is_empty() { name.clone() } else { id };
            (name, target)
        }
        Picked::Pick(_) => return false,
    };
    let existing = message
        .reactions
        .iter()
        .find(|have| (have.count > 0 || have.burst > 0) && same_reaction_target(have, &target, &display));
    let mine = message
        .reactions
        .iter()
        .any(|have| have.mine && same_reaction_target(have, &target, &display));
    let on = !mine;
    let emoji = existing
        .and_then(|have| have.file.as_ref().map(|file| file.id.clone()))
        .or_else(|| existing.map(|have| have.emoji.clone()))
        .unwrap_or(target);
    app.queue(
        Tag::React {
            conversation: conversation.clone(),
            message_id: message_id.to_owned(),
            emoji: emoji.clone(),
            on,
            burst: false,
        },
        Request::React {
            conversation,
            message_id: message_id.to_owned(),
            emoji,
            on,
            burst: false,
        },
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Connection, Msg, OpenConversation};
    use crate::keys::KeyContext;
    use crossterm::event::{KeyCode, KeyEvent};
    use protocol::{
        AccountStatus, Capabilities, Conversation, ConversationKind, MediaFile, MediaKind,
        Message, Response,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers, now: Instant) -> bool {
        app.update(Msg::Key(key(code, modifiers)), now)
    }

    fn conversation(network: Network) -> Conversation {
        let account = AccountKey {
            network,
            account: "1".into(),
        };
        Conversation::new(
            Key::new(&account, "c1"),
            ConversationKind::Direct,
            "Yusuf",
        )
    }

    fn account(network: Network, can: Capabilities) -> AccountStatus {
        AccountStatus {
            key: AccountKey {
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
            can,
            send_as: Vec::new(),
        }
    }

    fn app_with(network: Network, can: Capabilities, messages: Vec<Message>) -> (App, Instant) {
        let now = Instant::now();
        let row = conversation(network);
        let mut app = App::new(100, 30);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(network, can)];
        app.inbox.rows = vec![row.clone()];
        app.inbox.loaded = true;
        app.open = Some(OpenConversation {
            key: row.key.clone(),
            row,
            root: None,
            messages,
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
        (app, now)
    }

    #[test]
    fn reaction_line_shows_counts_custom_names_and_mine() {
        let reactions = vec![
            Reaction {
                emoji: "👍".into(),
                count: 2,
                mine: true,
                ..Reaction::default()
            },
            Reaction {
                emoji: ":party_parrot:".into(),
                count: 1,
                ..Reaction::default()
            },
        ];
        let line = reaction_line(&reactions, 60).expect("reaction line");
        let words = line.to_string();
        assert!(words.contains("[👍 2]"), "{words:?}");
        assert!(words.contains(":party_parrot: 1"), "{words:?}");
        assert!(reaction_line(&[], 60).is_none());
        // A narrow pane cuts the line with an ellipsis instead of overflowing.
        let narrow = reaction_line(&reactions, 8).unwrap().to_string();
        assert!(text::display_width(&narrow) <= 8, "{narrow:?}");
    }

    #[test]
    fn select_a_message_with_brackets_and_open_the_reaction_picker_with_plus() {
        let messages = vec![
            Message::plain("m1", "Yusuf", "one", 1, false),
            Message::plain("m2", "Yusuf", "two", 2, false),
        ];
        let (mut app, now) = app_with(Network::Discord, Capabilities::default(), messages);
        press(&mut app, KeyCode::Char('['), KeyModifiers::NONE, now);
        assert_eq!(
            app.picker.selected_message_id(&app.open.as_ref().unwrap().key),
            Some("m2")
        );
        press(&mut app, KeyCode::Char('['), KeyModifiers::NONE, now);
        assert_eq!(
            app.picker.selected_message_id(&app.open.as_ref().unwrap().key),
            Some("m1")
        );
        press(&mut app, KeyCode::Char(']'), KeyModifiers::NONE, now);
        assert_eq!(
            app.picker.selected_message_id(&app.open.as_ref().unwrap().key),
            Some("m2")
        );
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Char('+'), KeyModifiers::SHIFT, now);
        assert!(app.picker.is_open());
        assert_eq!(app.key_context(), KeyContext::Picker);
        // Opening the picker must not react or send anything.
        assert!(app.drain_requests().iter().all(|ask| !matches!(
            ask.request,
            Request::React { .. } | Request::Send { .. }
        )));
    }

    fn find_emoji_position(picker: &Picker, glyph: &str) -> Option<(usize, usize)> {
        for (row, line) in picker.rows.iter().enumerate() {
            if let emoji::Row::Cells(cells) = line {
                for (col, cell) in cells.iter().enumerate() {
                    if emoji::text_of(cell, 0, &picker.customs) == glyph {
                        return Some((row, col));
                    }
                }
            }
        }
        None
    }

    #[test]
    fn picking_an_emoji_reacts_only_on_enter_and_toggles_mine_off() {
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Discord, Capabilities::default(), messages);
        press(&mut app, KeyCode::Char('+'), KeyModifiers::SHIFT, now);
        let _ = app.drain_requests();
        for c in "thumbsup".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        press(&mut app, KeyCode::Up, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Left, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Down, KeyModifiers::NONE, now);
        // Still no reaction before Enter.
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::React { .. })));
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(!app.picker.is_open());
        let asks = app.drain_requests();
        let react = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::React { conversation, message_id, emoji, on, burst } => {
                    Some((conversation.clone(), message_id.clone(), emoji.clone(), *on, *burst))
                }
                _ => None,
            })
            .expect("Enter sends React");
        assert_eq!(react.0, app.open.as_ref().unwrap().key);
        assert_eq!(react.1, "m1");
        assert_eq!(react.2, "👍");
        assert!(react.3 && !react.4);

        // Now the message carries my reaction: picking 👍 again sends on=false.
        let key = app.open.as_ref().unwrap().key.clone();
        app.open.as_mut().unwrap().messages[0].reactions = vec![Reaction {
            emoji: "👍".into(),
            count: 1,
            mine: true,
            ..Reaction::default()
        }];
        app.picker.rules.insert(key, ReactionRules::default());
        press(&mut app, KeyCode::Char('+'), KeyModifiers::SHIFT, now);
        for c in "thumbsup".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let react = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::React { emoji, on, .. } => Some((emoji.clone(), *on)),
                _ => None,
            })
            .expect("Enter removes mine");
        assert_eq!(react, ("👍".to_owned(), false));
    }

    #[test]
    fn skin_tones_cycle_with_control_t_and_frequently_used_records_the_pick() {
        let account = AccountKey {
            network: Network::Discord,
            account: "reaction-tone-test".into(),
        };
        emoji::set_account(Some(&account));
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Discord, Capabilities::default(), messages);
        app.accounts[0].key = account.clone();
        app.open.as_mut().unwrap().key.account = account.account.clone();
        press(&mut app, KeyCode::Char('+'), KeyModifiers::SHIFT, now);
        for c in "wave".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        let picker = app.picker.picker.as_ref().unwrap();
        assert_eq!(picker.tone, 0);
        assert!(find_emoji_position(picker, "👋").is_some());
        press(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL, now);
        assert_eq!(app.picker.picker.as_ref().unwrap().tone, 1);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let react = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::React { emoji, on, .. } => Some((emoji.clone(), *on)),
                _ => None,
            })
            .expect("tone pick reacts");
        assert_eq!(react, ("👋\u{1F3FB}".to_owned(), true));
        assert!(emoji::recent().iter().any(|held| held == "👋\u{1F3FB}"));
    }

    #[test]
    fn custom_emoji_stickers_and_gifs_are_asked_when_their_tab_opens_and_picked_by_name() {
        let can = Capabilities {
            gifs: true,
            stickers: true,
            custom_emoji: EmojiScope::All,
            ..Capabilities::default()
        };
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Discord, can, messages);
        let _ = app.drain_requests();
        assert!(open_for_composer(&mut app));
        let asks = app.drain_requests();
        assert_eq!(asks.len(), 1, "only the Emoji tab's catalog is asked at first");
        let emoji_tag = asks[0].tag.clone();
        assert!(matches!(
            asks[0].request,
            Request::Catalog { kind: CatalogKind::Emoji, .. }
        ));
        let Tag::Catalog { kind, append, .. } = emoji_tag.clone() else {
            panic!("catalog tag");
        };
        assert_eq!((kind, append), (CatalogKind::Emoji, false));
        app.update(
            Msg::Answer {
                tag: emoji_tag,
                result: Ok(Box::new(Response::Catalog {
                    items: vec![CatalogItem {
                        id: "file-1".into(),
                        name: ":party_parrot:".into(),
                        file: Some(MediaFile::new("file-1", MediaKind::Image)),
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
        let picker = app.picker.picker.as_ref().unwrap();
        assert_eq!(picker.customs.len(), 1);
        assert_eq!(picker.customs[0].name, ":party_parrot:");
        // Search finds the custom emoji by its pack and shows it by name.
        for c in "lichen".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        let picker = app.picker.picker.as_ref().unwrap();
        assert!(find_emoji_position(picker, ":party_parrot:").is_some());
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(!app.picker.is_open());
        let key = app.open.as_ref().unwrap().key.clone();
        assert_eq!(app.composer_draft(&key).as_deref(), Some(":party_parrot:"));
        assert!(!app.composer.has_confirm());
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. } | Request::React { .. })));

        // Switching to GIFs asks only then; a search waits for the timer.
        assert!(open_for_composer(&mut app));
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        assert_eq!(asks.len(), 1);
        assert!(matches!(
            &asks[0].request,
            Request::Catalog { kind: CatalogKind::Gifs, query, .. } if query.is_empty()
        ));
        let tag = asks[0].tag.clone();
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(Response::Catalog {
                    items: vec![CatalogItem {
                        id: "gif-1".into(),
                        name: "Dancing Cat".into(),
                        file: None,
                        pack: "Trending".into(),
                        animated: true,
                        set: String::new(),
                        locked: false,
                    }],
                    cursor: None,
                })),
            },
            now,
        );
        assert_eq!(app.picker.picker.as_ref().unwrap().gifs.items.len(), 1);
        // Typing a GIF search does not ask straight away.
        press(&mut app, KeyCode::Char('c'), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('a'), KeyModifiers::NONE, now);
        assert!(app.drain_requests().iter().all(|ask| !matches!(ask.request, Request::Catalog { .. })));
        assert!(app.next_deadline().is_some());
        assert!(!app.on_timer(now));
        app.on_timer(now + QUIET + Duration::from_millis(1));
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Catalog { kind: CatalogKind::Gifs, .. }))
            .expect("debounced GIF search");
        assert!(matches!(
            &ask.request,
            Request::Catalog { kind: CatalogKind::Gifs, query, .. } if query == "ca"
        ));
        let Tag::Catalog { kind, token, append } = ask.tag.clone() else {
            panic!("search tag");
        };
        app.update(
            Msg::Answer {
                tag: ask.tag.clone(),
                result: Ok(Box::new(Response::Catalog {
                    items: vec![CatalogItem {
                        id: "gif-2".into(),
                        name: "Car".into(),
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
        assert_eq!(app.picker.picker.as_ref().unwrap().gifs.items.len(), 1);
        let _ = (kind, token, append);
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        assert!(!app.picker.is_open());
        assert!(app.composer.has_confirm(), "a GIF waits for confirmation");
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.request, Request::Send { .. })));
        press(&mut app, KeyCode::Char('y'), KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let sent = asks
            .iter()
            .find_map(|ask| match &ask.request {
                Request::Send { text, with, .. } => Some((text.clone(), with.pick.clone())),
                _ => None,
            })
            .expect("confirming sends the GIF");
        assert_eq!(sent, (String::new(), Some(Pick { kind: CatalogKind::Gifs, id: "gif-2".into() })));
        assert_eq!(app.composer_draft(&key).as_deref(), Some(":party_parrot:"), "typed text stays");

        // Stickers tab is asked on open too; the list shows the name.
        assert!(open_for_composer(&mut app));
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Catalog { kind: CatalogKind::Stickers, .. }
        )));
    }

    #[test]
    fn a_catalog_refusal_is_shown_in_chatds_words_and_stays_in_the_picker() {
        let can = Capabilities {
            gifs: true,
            ..Capabilities::default()
        };
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Discord, can, messages);
        let _ = app.drain_requests();
        assert!(open_for_composer(&mut app));
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let tag = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::Catalog { kind: CatalogKind::Gifs, .. }))
            .unwrap()
            .tag
            .clone();
        let detail = "GIFs are turned off in this workspace.";
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(Response::Error {
                    code: protocol::ErrorCode::Refused,
                    detail: detail.into(),
                })),
            },
            now,
        );
        assert_eq!(app.notice.as_deref(), Some(detail));
        assert!(app.picker.is_open());
        assert_eq!(
            app.picker.picker.as_ref().unwrap().gifs.failed.as_deref(),
            Some(detail)
        );
    }

    #[test]
    fn a_react_refusal_is_shown_in_chatds_words() {
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Telegram, Capabilities::default(), messages);
        press(&mut app, KeyCode::Char('+'), KeyModifiers::SHIFT, now);
        for c in "star".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        let picker = app.picker.picker.as_ref().unwrap();
        assert!(picker
            .rows
            .iter()
            .flat_map(|row| match row {
                emoji::Row::Cells(cells) => cells.clone(),
                emoji::Row::Label(_) => Vec::new(),
            })
            .any(|cell| emoji::text_of(&cell, 0, &[]) == "⭐"));
        let _ = picker;
        press(&mut app, KeyCode::Enter, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let ask = asks
            .iter()
            .find(|ask| matches!(ask.request, Request::React { .. }))
            .expect("react request");
        let detail = "That reaction isn't allowed here.";
        app.update(
            Msg::Answer {
                tag: ask.tag.clone(),
                result: Ok(Box::new(Response::Error {
                    code: protocol::ErrorCode::Refused,
                    detail: detail.into(),
                })),
            },
            now,
        );
        assert_eq!(app.notice.as_deref(), Some(detail));
    }

    #[test]
    fn reaction_rules_narrow_the_picker_and_update_an_open_one() {
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Discord, Capabilities::default(), messages);
        let key = app.open.as_ref().unwrap().key.clone();
        app.picker.rules.insert(
            key.clone(),
            ReactionRules {
                set: ReactionSet::Only,
                only: vec!["👍".into(), "❤".into()],
                join: false,
                ..ReactionRules::default()
            },
        );
        press(&mut app, KeyCode::Char('+'), KeyModifiers::SHIFT, now);
        let picker = app.picker.picker.as_ref().unwrap();
        let shown: Vec<String> = picker
            .rows
            .iter()
            .flat_map(|row| match row {
                emoji::Row::Cells(cells) => cells
                    .iter()
                    .map(|cell| emoji::text_of(cell, picker.tone, &picker.customs))
                    .collect::<Vec<_>>(),
                emoji::Row::Label(_) => Vec::new(),
            })
            .collect();
        assert!(shown.contains(&"👍".to_owned()));
        assert!(shown.contains(&"❤️".to_owned()));
        assert!(!shown.contains(&"🎉".to_owned()));
        // The rules answer also narrows an already open picker.
        let asks = app.picker.set_rules(
            key,
            ReactionRules {
                set: ReactionSet::Off,
                why: "Reactions are off here.".into(),
                ..ReactionRules::default()
            },
        );
        assert!(asks.is_empty());
        let picker = app.picker.picker.as_ref().unwrap();
        // With them off nothing is offered, rather than offering a reaction chatd refuses.
        assert!(picker.rows.is_empty());
    }

    #[test]
    fn messages_draw_reactions_and_highlight_the_selected_message() {
        let mut first = Message::plain("m1", "Yusuf", "hello", 1, false);
        first.reactions = vec![Reaction {
            emoji: "👍".into(),
            count: 2,
            mine: true,
            ..Reaction::default()
        }];
        let messages = vec![first, Message::plain("m2", "Yusuf", "later", 2, false)];
        let (mut app, now) = app_with(Network::Discord, Capabilities::default(), messages);
        press(&mut app, KeyCode::Char('['), KeyModifiers::NONE, now);
        press(&mut app, KeyCode::Char('['), KeyModifiers::NONE, now);
        assert_eq!(
            app.picker.selected_message_id(&app.open.as_ref().unwrap().key),
            Some("m1")
        );
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let rows: Vec<String> = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect();
        let screen = rows.join("\n");
        assert!(screen.contains("[👍") && screen.contains("2]"), "{screen}");
        // The selected message's body row is highlighted.
        let body_row = rows
            .iter()
            .position(|row| row.contains("hello"))
            .expect("body row");
        let x = (0u16..width as u16)
            .find(|x| buffer[(*x, body_row as u16)].symbol() == "h")
            .expect("body cell");
        let cell = &buffer[(x, body_row as u16)];
        assert_eq!(cell.style().bg, Some(Color::DarkGray));
    }

    #[test]
    fn picker_overlay_draws_tabs_search_and_names_on_a_test_backend() {
        let can = Capabilities {
            gifs: true,
            stickers: true,
            custom_emoji: EmojiScope::All,
            ..Capabilities::default()
        };
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Discord, can, messages);
        let _ = app.drain_requests();
        assert!(open_for_composer(&mut app));
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Tab, KeyModifiers::NONE, now);
        let asks = app.drain_requests();
        let tag = asks[0].tag.clone();
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(Response::Catalog {
                    items: vec![CatalogItem {
                        id: "gif-2".into(),
                        name: "Dancing Cat".into(),
                        file: None,
                        pack: "Trending".into(),
                        animated: true,
                        set: String::new(),
                        locked: false,
                    }],
                    cursor: None,
                })),
            },
            now,
        );
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &app, frame.area())).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let screen: String = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("GIFs"), "{screen}");
        assert!(screen.contains("Dancing Cat"), "{screen}");
        assert!(screen.contains("Trending"), "{screen}");
        assert!(screen.contains("Search:"), "{screen}");
    }

    #[test]
    fn picker_search_types_option_digits_composed_chars_and_command_keys_as_text() {
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Discord, Capabilities::default(), messages);
        let _ = app.drain_requests();
        assert!(open_for_composer(&mut app));
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Char('1'), KeyModifiers::ALT, now);
        press(&mut app, KeyCode::Char('¡'), KeyModifiers::NONE, now);
        for c in ['q', 'j', 'k', 'x', 't', 's', 'i', 'n', 'f', 'r', ' '] {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        assert_eq!(app.picker.picker.as_ref().unwrap().query, "1¡qjkxtsinfr ");
        assert!(!app.quit);
        assert_eq!(app.inbox.network, None);
        let asks = app.drain_requests();
        assert!(asks
            .iter()
            .all(|ask| !matches!(ask.request, Request::Inbox { .. } | Request::React { .. } | Request::Send { .. })));
        assert!(app.picker.is_open());
    }


    #[test]
    fn picker_asks_media_for_visible_custom_emoji_pictures() {
        let can = Capabilities {
            custom_emoji: EmojiScope::All,
            ..Capabilities::default()
        };
        let (mut app, now) = app_with(Network::Discord, can, Vec::new());
        let (tx, _rx) = std::sync::mpsc::channel();
        app.configure_media(crate::media::DEFAULT_FONT, tx);
        let _ = app.drain_requests();
        assert!(open_for_composer(&mut app));
        let asks = app.drain_requests();
        let tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::Catalog { kind: CatalogKind::Emoji, .. }))
            .map(|ask| ask.tag.clone())
            .expect("emoji catalog asked");
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(Response::Catalog {
                    items: vec![CatalogItem {
                        id: "file-1".into(),
                        name: ":party_parrot:".into(),
                        file: Some(MediaFile::new("file-1", MediaKind::Image)),
                        pack: String::new(),
                        animated: false,
                        set: String::new(),
                        locked: false,
                    }],
                    cursor: None,
                })),
            },
            now,
        );
        let asks = app.drain_requests();
        assert!(
            asks.iter().any(|ask| matches!(
                &ask.request,
                Request::Fetch { ids, .. } if ids.iter().any(|id| id == "file-1")
            )),
            "the visible custom emoji picture is fetched: {:?}",
            asks.iter().map(|ask| &ask.request).collect::<Vec<_>>()
        );
    }


    fn mouse(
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

    fn click_at(app: &mut App, column: u16, row: u16, now: Instant) -> bool {
        app.update(
            mouse(
                crossterm::event::MouseEventKind::Down(
                    crossterm::event::MouseButton::Left,
                ),
                column,
                row,
            ),
            now,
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
    fn mouse_click_on_a_reaction_picker_cell_reacts() {
        let messages = vec![Message::plain("m1", "Yusuf", "hello", 1, false)];
        let (mut app, now) = app_with(Network::Discord, Capabilities::default(), messages);
        let _ = app.drain_requests();
        press(&mut app, KeyCode::Char('+'), KeyModifiers::SHIFT, now);
        let _ = app.drain_requests();
        for c in "thumbsup".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        let picker = app.picker.picker.as_ref().unwrap();
        let (row_index, col) = find_emoji_position(picker, "👍").expect("thumbsup cell");
        let geo = picker_geometry(app.width, app.height, picker.setup.tabs.len()).unwrap();
        let visible = usize::from(geo.grid.height);
        let start = picker.emoji_scroll.min(picker.rows.len().saturating_sub(visible));
        assert!(row_index >= start && row_index < start + visible);
        let x = geo.grid.x + (col as u16) * CELL_WIDTH as u16 + 1;
        let y = geo.grid.y + (row_index - start) as u16;
        let _ = app.drain_requests();
        assert!(click_at(&mut app, x, y, now));
        assert!(!app.picker.is_open());
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::React { message_id, emoji, on: true, .. }
                if message_id == "m1" && emoji == "👍"
        )));
        assert!(no_send_delete_or_direct(&asks));
    }

    #[test]
    fn mouse_click_in_the_composer_picker_inserts_emoji_and_confirms_gifs() {
        let can = Capabilities {
            gifs: true,
            ..Capabilities::default()
        };
        let (mut app, now) = app_with(Network::Discord, can, Vec::new());
        let key = app.open.as_ref().unwrap().key.clone();
        let _ = app.drain_requests();
        assert!(open_for_composer(&mut app));
        let _ = app.drain_requests();
        for c in "thumbsup".chars() {
            press(&mut app, KeyCode::Char(c), KeyModifiers::NONE, now);
        }
        let picker = app.picker.picker.as_ref().unwrap();
        let (row_index, col) = find_emoji_position(picker, "👍").expect("thumbsup cell");
        let geo = picker_geometry(app.width, app.height, picker.setup.tabs.len()).unwrap();
        let visible = usize::from(geo.grid.height);
        let start = picker.emoji_scroll.min(picker.rows.len().saturating_sub(visible));
        let x = geo.grid.x + (col as u16) * CELL_WIDTH as u16 + 1;
        let y = geo.grid.y + (row_index - start) as u16;
        assert!(click_at(&mut app, x, y, now));
        assert!(!app.picker.is_open());
        assert_eq!(app.composer_draft(&key).as_deref(), Some("👍"));
        assert!(app.composer.focused);
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));
        assert!(asks.iter().all(|ask| !matches!(ask.request, Request::React { .. })));

        // Clicking a GIF entry asks to confirm before anything sends.
        assert!(open_for_composer(&mut app));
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
        let geo = picker_geometry(app.width, app.height, 2).unwrap();
        let _ = app.drain_requests();
        assert!(click_at(&mut app, geo.grid.x + 1, geo.grid.y, now));
        assert!(!app.picker.is_open());
        assert!(app.composer.has_confirm(), "picking a GIF waits for confirmation");
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));
        press(&mut app, KeyCode::Char('n'), KeyModifiers::NONE, now);
        assert!(!app.composer.has_confirm());
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));
    }

    #[test]
    fn mouse_wheel_in_the_picker_moves_selection_without_closing_or_changing_focus() {
        let (mut app, now) = app_with(Network::Discord, Capabilities::default(), Vec::new());
        let key = app.open.as_ref().unwrap().key.clone();
        let _ = app.drain_requests();
        assert!(open_for_composer(&mut app));
        let _ = app.drain_requests();
        let geo = picker_geometry(app.width, app.height, 1).unwrap();
        let before = app.picker.picker.as_ref().unwrap().selected;
        let x = geo.grid.x + 2;
        let y = geo.grid.y + 1;
        let changed = app.update(
            mouse(crossterm::event::MouseEventKind::ScrollDown, x, y),
            now,
        );
        assert!(changed);
        assert!(app.picker.is_open());
        let after = app.picker.picker.as_ref().unwrap().selected;
        assert_ne!(before, after);
        assert!(!app.composer.focused);
        assert_eq!(app.composer_draft(&key), None);
        let asks = app.drain_requests();
        assert!(no_send_delete_or_direct(&asks));
        assert!(asks.iter().all(|ask| !matches!(ask.request, Request::React { .. })));
    }

}
