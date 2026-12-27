//! The network bar across the top and the middle navigation pane.
//!
//! Phase 1 showed the signed-in networks as a read-only rail (now a one-row bar across the top)
//! and the unified Inbox as one selectable list. Phase 2 task D adds the network Home, Folders, Spaces, the Space tree with
//! its groups, followed Threads and forum Topics, with unread and mention badges. The middle
//! pane shows one list at a time; `Esc` goes back up the stack, and opening a conversation (a
//! thread or a forum topic included) shows its messages in place of the message pane.

use crate::icons;
use crate::app::{App, Connection, Tag};
use crate::text;
use protocol::{
    AccountKey, AccountStatus, Badge, Conversation, ConversationKind, Folder, Group, InboxCounts,
    InboxFilter, Key, Link, Network, Request, Shelf, Space, TopicSort, PAGE_LIMIT, ROWS_WATCHED,
};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;
use std::collections::HashSet;
use std::time::Instant;

/// The largest page chatd answers for `Tree` (protocol: up to 500 rows).
pub const TREE_PAGE: u32 = 500;

/// Which list the middle pane shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Inbox,
    Home {
        network: Network,
        folder: Option<String>,
        shelf: Shelf,
    },
    Folders {
        network: Network,
    },
    Spaces {
        network: Network,
        folder: Option<String>,
    },
    Tree {
        space: Key,
        name: String,
    },
    Threads {
        space: Key,
        name: String,
    },
    Topics {
        forum: Key,
        title: String,
    },
}

impl View {
    pub fn is_inbox(&self) -> bool {
        matches!(self, View::Inbox)
    }

    fn network(&self) -> Option<Network> {
        match self {
            View::Inbox => None,
            View::Home { network, .. }
            | View::Folders { network }
            | View::Spaces { network, .. } => Some(*network),
            View::Tree { space, .. } | View::Threads { space, .. } => Some(space.network),
            View::Topics { forum, .. } => Some(forum.network),
        }
    }
}

/// State of the middle navigation pane, separate from the Inbox's own list state.
#[derive(Debug, Default)]
pub struct NavState {
    pub view: View,
    // navigation data for the active view
    /// Views to return to with `Esc`, innermost last.
    pub stack: Vec<View>,
    pub groups: Vec<Group>,
    pub conversations: Vec<Conversation>,
    pub spaces: Vec<Space>,
    pub folders: Vec<Folder>,
    pub total: u32,
    pub conv_loaded: bool,
    pub conv_loading: bool,
    pub conv_loading_more: bool,
    pub folders_loaded: bool,
    pub folders_loading: bool,
    pub spaces_loaded: bool,
    pub spaces_loading: bool,
    pub selected: usize,
    pub scroll: usize,
    pub epoch: u64,
}

impl NavState {
    pub fn is_inbox(&self) -> bool {
        self.view.is_inbox()
    }
}

/// One drawn line of a navigation list.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum NavRow {
    Header(String),
    Folder(Folder),
    Space(Space),
    Group {
        group: Group,
        space: Key,
        rollup: Rollup,
    },
    Conversation {
        row: Conversation,
        depth: u8,
    },
    Threads {
        space: Key,
        name: String,
    },
}

impl NavRow {
    fn selectable(&self) -> bool {
        !matches!(self, NavRow::Header(_))
    }
}

/// Apps listed under the open Apps row before "Show n more".
pub const APPS_SHOWN: usize = 8;

/// The folded bots and apps in the Inbox, newest first.
#[derive(Debug, Clone, PartialEq)]
pub struct AppsDisplay {
    pub members: Vec<Conversation>,
    pub open: bool,
}

impl AppsDisplay {
    pub fn unread(&self) -> bool {
        self.members.iter().any(|app| app.badge() != Badge::None)
    }

    pub fn mentions(&self) -> u32 {
        self.members
            .iter()
            .filter(|app| !app.muted)
            .map(|app| app.mentions)
            .sum()
    }

    pub fn names(&self) -> String {
        let names: Vec<&str> = self
            .members
            .iter()
            .take(3)
            .map(|app| app.title.as_str())
            .collect();
        match self.members.len().saturating_sub(3) {
            0 => names.join(", "),
            more => format!("{} +{more}", names.join(", ")),
        }
    }
}

/// One drawn row of the Inbox list.
#[derive(Debug, Clone, PartialEq)]
pub enum InboxRow {
    Conversation(Conversation),
    Apps(AppsDisplay),
    App(Conversation),
    AppsMore(usize),
}

impl InboxRow {
    pub fn conversation(&self) -> Option<&Conversation> {
        match self {
            InboxRow::Conversation(row) | InboxRow::App(row) => Some(row),
            _ => None,
        }
    }
}

/// What the Inbox selection keeps its place by when rows change under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxAnchor {
    Conversation(Key),
    Apps,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

fn same_day(now: i64, at: i64) -> bool {
    let left = crate::time::local_day(now);
    let right = crate::time::local_day(at);
    left.year == right.year && left.of_year == right.of_year
}

fn days_ago(now: i64, at: i64) -> u32 {
    (0..7)
        .find(|days| same_day(now - i64::from(*days) * 86_400, at))
        .unwrap_or(7)
}

fn day_order(now: i64, conversation: &Conversation, all: bool) -> u8 {
    if all && conversation.starred {
        0
    } else {
        match days_ago(now, conversation.updated) {
            0 => 1,
            1 => 2,
            2..=6 => 3,
            _ => 4,
        }
    }
}

fn folded_bot(conversation: &Conversation, filter: InboxFilter) -> bool {
    conversation.bot
        && !conversation.starred
        && !(conversation.mentions > 0 && filter == InboxFilter::Mentions)
}

fn push_apps_rows(out: &mut Vec<InboxRow>, apps: &AppsDisplay, apps_all: bool) {
    out.push(InboxRow::Apps(apps.clone()));
    if apps.open {
        let shown = if apps_all {
            apps.members.len()
        } else {
            APPS_SHOWN.min(apps.members.len())
        };
        out.extend(
            apps.members
                .iter()
                .take(shown)
                .cloned()
                .map(InboxRow::App),
        );
        if apps.members.len() > shown {
            out.push(InboxRow::AppsMore(apps.members.len() - shown));
        }
    }
}

/// The Inbox as drawn: bots and apps folded into one Apps row, shown only while unread or open,
/// placed after the people of its day group (or at the end of a Unread list).
pub fn inbox_rows(app: &App) -> Vec<InboxRow> {
    let now = unix_now();
    let filter = app.inbox.filter;
    let all = !matches!(filter, InboxFilter::Unread);
    let mut members: Vec<Conversation> = app
        .inbox
        .rows
        .iter()
        .filter(|row| folded_bot(row, filter))
        .cloned()
        .collect();
    members.sort_by_key(|app| std::cmp::Reverse(app.updated));
    let apps = AppsDisplay {
        members,
        open: app.inbox.apps_open,
    };
    let shown_apps = !apps.members.is_empty() && (apps.open || apps.unread());
    let apps_day = shown_apps.then(|| day_order(now, &apps.members[0], false));
    let mut out = Vec::with_capacity(app.inbox.rows.len() + 8);
    let mut apps_left = shown_apps.then_some(apps);
    for row in app.inbox.rows.iter().filter(|row| !folded_bot(row, filter)) {
        if all {
            if let (Some(apps), Some(wanted)) = (&apps_left, apps_day) {
                if day_order(now, row, true) > wanted {
                    push_apps_rows(&mut out, apps, app.inbox.apps_all);
                    apps_left = None;
                }
            }
        }
        out.push(InboxRow::Conversation(row.clone()));
    }
    if let Some(apps) = apps_left {
        push_apps_rows(&mut out, &apps, app.inbox.apps_all);
    }
    out
}

pub fn inbox_row_count(app: &App) -> usize {
    inbox_rows(app).len()
}

pub fn inbox_anchor_at(app: &App, index: usize) -> Option<InboxAnchor> {
    match inbox_rows(app).get(index)? {
        InboxRow::Conversation(row) | InboxRow::App(row) => {
            Some(InboxAnchor::Conversation(row.key.clone()))
        }
        InboxRow::Apps(_) | InboxRow::AppsMore(_) => Some(InboxAnchor::Apps),
    }
}

pub fn inbox_anchor_index(app: &App, anchor: &InboxAnchor) -> Option<usize> {
    inbox_rows(app).iter().position(|row| match (row, anchor) {
        (InboxRow::Conversation(known) | InboxRow::App(known), InboxAnchor::Conversation(key)) => {
            known.key == *key
        }
        (InboxRow::Apps(_) | InboxRow::AppsMore(_), InboxAnchor::Apps) => true,
        _ => false,
    })
}

/// What a collapsed Group says about its loaded conversations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rollup {
    pub mentions: u32,
    pub dot: bool,
}

impl Rollup {
    fn of<'a>(rows: impl IntoIterator<Item = &'a Conversation>) -> Rollup {
        let mut rollup = Rollup::default();
        for row in rows {
            if row.mentions > 0 {
                rollup.mentions += row.mentions;
            } else if row.unread > 0 && !row.muted {
                rollup.dot = true;
            }
        }
        rollup
    }
}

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

/// What the network bar filters the Inbox to when clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterTarget {
    All,
    Network(Network),
}

#[derive(Debug, Clone)]
struct BarEntry {
    target: FilterTarget,
    /// The network's shape or logo, or the whole label of the `All` entry.
    mark: &'static str,
    name: &'static str,
    unread: bool,
    active: bool,
    emphasised: bool,
    link: Option<Link>,
}

fn bar_entries(app: &App) -> Vec<BarEntry> {
    let mut entries = vec![BarEntry {
        target: FilterTarget::All,
        mark: "All",
        name: "",
        unread: false,
        active: app.nav.is_inbox() && app.inbox.network.is_none(),
        emphasised: false,
        link: None,
    }];
    let emphasised = emphasised_network(app);
    for (network, _) in app.numbered_networks() {
        let accounts: Vec<&AccountStatus> = app
            .accounts
            .iter()
            .filter(|account| account.key.network == network)
            .collect();
        let link = app
            .networks
            .iter()
            .find(|status| status.network == network)
            .map_or(Link::SignedOut, |status| status.link);
        let unread = accounts
            .iter()
            .any(|account| account.unread || account.attention > 0);
        entries.push(BarEntry {
            target: FilterTarget::Network(network),
            mark: icons::mark(network, app.nerd_icons),
            name: network.label(),
            unread,
            active: app.nav.view.network().or(app.inbox.network) == Some(network),
            emphasised: emphasised == Some(network),
            link: Some(link),
        });
    }
    entries
}

fn bar_entry_style(entry: &BarEntry) -> Style {
    let mut style = match (entry.target, entry.link) {
        (_, Some(Link::Offline | Link::Expired | Link::SignedOut)) => {
            Style::default().fg(Color::Red)
        }
        (FilterTarget::Network(network), _) => Style::default().fg(icons::color(network)),
        (FilterTarget::All, _) => Style::default().fg(Color::Gray),
    };
    if entry.emphasised {
        style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }
    if entry.active {
        style = style.bg(Color::DarkGray).add_modifier(Modifier::BOLD);
    }
    style
}

fn down(entry: &BarEntry) -> bool {
    matches!(entry.link, Some(Link::Offline | Link::Expired | Link::SignedOut))
}

fn bar_entry_width(entry: &BarEntry, name_width: Option<usize>, compact: bool) -> usize {
    let mark = text::display_width(entry.mark) + if down(entry) { 2 } else { 0 };
    let bullet = if entry.unread {
        if compact { 1 } else { 2 }
    } else {
        0
    };
    let brackets = if entry.active { 2 } else { 0 };
    let name = name_width
        .map(|width| width.min(text::display_width(entry.name)))
        .map_or(0, |width| if width == 0 { 0 } else { width + 1 });
    mark + bullet + brackets + name
}

fn bar_entry_text(entry: &BarEntry, name: Option<&str>, compact: bool) -> String {
    let mut inner = entry.mark.to_owned();
    if let Some(name) = name {
        if !name.is_empty() {
            inner.push(' ');
            inner.push_str(name);
        }
    }
    if down(entry) {
        inner.push_str(" ⚠");
    }
    if entry.unread {
        if compact {
            inner.push('•');
        } else {
            inner.push_str(" •");
        }
    }
    if entry.active {
        format!("[{inner}]")
    } else {
        inner
    }
}

fn shorten_name(name: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text::display_width(name) <= width {
        return name.to_owned();
    }
    if width == 1 {
        return name.chars().take(1).collect();
    }
    text::truncate(name, width)
}

fn distribute_name_widths(natural: &[usize], budget: usize) -> Vec<usize> {
    let mut got = vec![0usize; natural.len()];
    let mut remaining = budget;
    while remaining > 0 {
        let open: Vec<usize> = (0..natural.len())
            .filter(|&index| got[index] < natural[index])
            .collect();
        if open.is_empty() {
            break;
        }
        let share = remaining / open.len();
        if share == 0 {
            for index in open {
                if remaining == 0 {
                    break;
                }
                if got[index] < natural[index] {
                    got[index] += 1;
                    remaining -= 1;
                }
            }
            break;
        }
        for index in open {
            let want = natural[index] - got[index];
            let give = share.min(want);
            got[index] += give;
            remaining -= give;
        }
    }
    got
}

#[derive(Debug, Clone)]
struct BarCell {
    target: FilterTarget,
    entry: BarEntry,
    rect: Rect,
    text: String,
}

/// Lays the bar entries out across `area.width`. Full names are kept when they fit; when they do
/// not, names are shortened to fit every entry, and on very narrow widths only the numbers (plus
/// brackets, bullets) remain. Every entry stays on screen and clickable.
fn bar_cells(app: &App, area: Rect) -> Vec<BarCell> {
    let entries = bar_entries(app);
    let width = usize::from(area.width);
    if entries.is_empty() || width == 0 {
        return Vec::new();
    }
    let count = entries.len();
    let gaps = count - 1;
    let full_widths: Vec<usize> = entries
        .iter()
        .map(|entry| {
            bar_entry_width(entry, Some(text::display_width(entry.name)), false)
        })
        .collect();
    let full_total: usize = full_widths.iter().sum();
    let mut gap = 1usize;
    let texts: Vec<String> = if full_total + gaps * 2 <= width {
        gap = 2;
        entries
            .iter()
            .map(|entry| bar_entry_text(entry, Some(entry.name), false))
            .collect()
    } else if full_total + gaps <= width {
        entries
            .iter()
            .map(|entry| bar_entry_text(entry, Some(entry.name), false))
            .collect()
    } else {
        let fixed_total: usize = entries
            .iter()
            .map(|entry| {
                bar_entry_width(entry, Some(1), false) - text::display_width(entry.name).min(1)
            })
            .sum::<usize>()
            + gaps;
        if width >= fixed_total + count {
            let budget = width - fixed_total;
            let natural: Vec<usize> = entries
                .iter()
                .map(|entry| text::display_width(entry.name))
                .collect();
            let allocated = distribute_name_widths(&natural, budget);
            entries
                .iter()
                .zip(allocated)
                .map(|(entry, name_width)| {
                    let name = shorten_name(entry.name, name_width);
                    bar_entry_text(entry, Some(&name), false)
                })
                .collect()
        } else {
            let compact_total: usize = entries
                .iter()
                .map(|entry| bar_entry_width(entry, None, true))
                .sum();
            gap = usize::from(compact_total + gaps <= width);
            entries
                .iter()
                .map(|entry| bar_entry_text(entry, None, true))
                .collect()
        }
    };
    let mut cells = Vec::with_capacity(count);
    let mut x = area.x;
    let right = area.right();
    for (index, (entry, text)) in entries.into_iter().zip(texts).enumerate() {
        if x >= right {
            break;
        }
        let text = text::truncate(&text, usize::from(right - x));
        let w = u16::try_from(text::display_width(&text)).unwrap_or(u16::MAX);
        cells.push(BarCell {
            target: entry.target,
            entry,
            rect: Rect::new(x, area.y, w, 1),
            text,
        });
        x = x.saturating_add(w);
        if index + 1 < count {
            x = x.saturating_add(gap as u16);
        }
    }
    cells
}

/// Draws the one-row network filter bar across the top of the screen.
pub fn draw_network_bar(frame: &mut Frame, app: &App, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let cells = bar_cells(app, area);
    let note_x = cells
        .last()
        .map_or(area.x, |cell| cell.rect.right().saturating_add(2));
    for cell in cells {
        let style = bar_entry_style(&cell.entry);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(cell.text, style))),
            cell.rect,
        );
    }
    if app.numbered_networks().is_empty() && note_x < area.right() {
        let words = match app.connection {
            Connection::Starting => "starting…",
            Connection::Live { .. } => "no accounts",
            Connection::Reconnecting => "reconnecting…",
            Connection::Failed(_) => "not running",
        };
        let rect = Rect::new(
            note_x,
            area.y,
            area.right().saturating_sub(note_x),
            1,
        );
        frame.render_widget(
            Paragraph::new(text::truncate(words, usize::from(rect.width)))
                .style(Style::default().fg(Color::DarkGray)),
            rect,
        );
    }
}

/// The bar entry under a point, using the same layout as `draw_network_bar`.
pub fn bar_at(app: &App, area: Rect, col: u16, row: u16) -> Option<FilterTarget> {
    if row < area.y || row >= area.bottom() {
        return None;
    }
    bar_cells(app, area)
        .into_iter()
        .find(|cell| col >= cell.rect.x && col < cell.rect.right())
        .map(|cell| cell.target)
}

pub fn inbox_title(app: &App) -> String {
    match app.inbox.network {
        Some(network) => format!(" Inbox{} ", network_suffix(app, network)),
        None => " Inbox ".to_owned(),
    }
}

/// The clickable All / Unread control on the Inbox title line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxFilterTarget {
    All,
    Unread,
}

struct FilterCell {
    target: InboxFilterTarget,
    start: usize,
    end: usize,
}

fn inbox_header(app: &App) -> (Line<'static>, Vec<FilterCell>) {
    let base = inbox_title(app).trim_end().to_owned();
    let all_label = if app.inbox.filter == InboxFilter::All {
        "[All]"
    } else {
        "All"
    };
    let unread_text = format!("Unread {}", app.inbox.counts.unread);
    let unread_label = if app.inbox.filter == InboxFilter::Unread {
        format!("[{unread_text}]")
    } else {
        unread_text
    };
    let mut cells = Vec::new();
    let mut col = text::display_width(&base) + 2;
    let mut spans = vec![Span::raw(format!("{base}  "))];
    for (target, label, active) in [
        (InboxFilterTarget::All, all_label, app.inbox.filter == InboxFilter::All),
        (
            InboxFilterTarget::Unread,
            unread_label.as_str(),
            app.inbox.filter == InboxFilter::Unread,
        ),
    ] {
        let width = text::display_width(label);
        cells.push(FilterCell {
            target,
            start: col,
            end: col + width,
        });
        let style = if active {
            Style::default()
                .fg(Color::Black)
                .bg(Color::White)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::Gray)
        };
        spans.push(Span::styled(label.to_owned(), style));
        spans.push(Span::raw("  "));
        col += width + 2;
    }
    (Line::from(spans), cells)
}

/// The All / Unread control under a point on the Inbox title line.
pub fn inbox_filter_at(
    app: &App,
    area: Rect,
    col: u16,
    row: u16,
) -> Option<InboxFilterTarget> {
    if !app.nav.is_inbox() || row != area.y || col <= area.x || col + 1 >= area.right() {
        return None;
    }
    let (_, cells) = inbox_header(app);
    let inside = usize::from(col - area.x - 1);
    cells
        .into_iter()
        .find(|cell| inside >= cell.start && inside < cell.end)
        .map(|cell| cell.target)
}

fn network_suffix(app: &App, network: Network) -> String {
    format!(" · {} {}", icons::mark(network, app.nerd_icons), network.label())
}

fn view_title(app: &App) -> String {
    match &app.nav.view {
        View::Inbox => inbox_title(app),
        View::Home {
            network, folder, ..
        } => match folder {
            Some(id) => {
                let name = app
                    .nav
                    .folders
                    .iter()
                    .find(|folder| folder.key.id == *id)
                    .map(|folder| folder_name(folder, &app.nav.spaces))
                    .unwrap_or_else(|| id.clone());
                format!(" {name} · {} ", network.label())
            }
            None => format!(" Home{} ", network_suffix(app, *network)),
        },
        View::Folders { network } => format!(" Folders{} ", network_suffix(app, *network)),
        View::Spaces { network, folder } => match folder {
            Some(id) => {
                let name = app
                    .nav
                    .folders
                    .iter()
                    .find(|folder| folder.key.id == *id)
                    .map(|folder| folder_name(folder, &app.nav.spaces))
                    .unwrap_or_else(|| id.clone());
                format!(" {name} · {} ", network.label())
            }
            None => format!(" Spaces{} ", network_suffix(app, *network)),
        },
        View::Tree { name, .. } => format!(" Tree · {name} "),
        View::Threads { name, .. } => format!(" Threads · {name} "),
        View::Topics { title, .. } => format!(" Topics · {title} "),
    }
}

pub fn draw_inbox(frame: &mut Frame, app: &App, area: Rect) {
    if app.nav.is_inbox() {
        draw_inbox_list(frame, app, area);
    } else {
        draw_nav(frame, app, area);
    }
    draw_view_link(frame, app, area);
}

fn list_top(scroll: usize, len: usize) -> usize {
    if len == 0 {
        0
    } else {
        scroll.min(len - 1)
    }
}

/// Rows at the bottom of the list pane kept for the rule and the link to the other view.
const FOOTER_ROWS: u16 = 2;

/// Where the list pane's rows go: inside the border, above the link to the other view. A pane
/// too short for both keeps the whole inside for rows.
pub(crate) fn list_area(pane: Rect) -> Rect {
    let mut inner = super::inner(pane);
    if inner.height > FOOTER_ROWS {
        inner.height -= FOOTER_ROWS;
    }
    inner
}

/// The line the link to the other view is on, when the pane is tall enough to have one.
fn link_row(pane: Rect) -> Option<Rect> {
    let inner = super::inner(pane);
    (inner.height > FOOTER_ROWS && inner.width > 0)
        .then(|| Rect::new(inner.x, inner.bottom() - 1, inner.width, 1))
}

/// Whether a point is on the link to the other view.
pub fn view_link_at(pane: Rect, col: u16, row: u16) -> bool {
    link_row(pane)
        .is_some_and(|link| row == link.y && col >= link.x && col < link.right())
}

fn draw_view_link(frame: &mut Frame, app: &App, pane: Rect) {
    let Some(link) = link_row(pane) else {
        return;
    };
    let rule = "─".repeat(usize::from(link.width));
    frame.render_widget(
        Paragraph::new(rule).style(Style::default().fg(Color::DarkGray)),
        Rect::new(link.x, link.y - 1, link.width, 1),
    );
    let words = if app.nav.is_inbox() { "→ Home" } else { "→ Inbox" };
    frame.render_widget(
        Paragraph::new(text::truncate(words, usize::from(link.width))),
        link,
    );
}

fn point_in_list(area: Rect, col: u16, row: u16) -> Option<(Rect, usize, usize)> {
    let inner = list_area(area);
    if inner.width == 0 || inner.height == 0 {
        return None;
    }
    if col < inner.x || col >= inner.right() || row < inner.y || row >= inner.bottom() {
        return None;
    }
    Some((inner, usize::from(col - inner.x), usize::from(row - inner.y)))
}

/// The Inbox row index under a point in the conversations pane, using the same top and row
/// mapping as `draw_inbox_list`.
pub fn inbox_row_at(app: &App, area: Rect, col: u16, row: u16) -> Option<usize> {
    if !app.nav.is_inbox() {
        return None;
    }
    let (_, _, offset) = point_in_list(area, col, row)?;
    let rows = inbox_rows(app);
    let top = list_top(app.inbox.scroll, rows.len());
    let index = top + offset;
    (index < rows.len()).then_some(index)
}

/// The navigation row index under a point in the conversations pane, using the same top and
/// row mapping as `draw_nav`.
pub fn nav_row_at(app: &App, area: Rect, col: u16, row: u16) -> Option<usize> {
    if app.nav.is_inbox() {
        return None;
    }
    let (_, _, offset) = point_in_list(area, col, row)?;
    let rows = nav_rows(app);
    let top = list_top(app.nav.scroll, rows.len());
    let index = top + offset;
    (index < rows.len()).then_some(index)
}

fn draw_inbox_list(frame: &mut Frame, app: &App, area: Rect) {
    let (title, _) = inbox_header(app);
    let block = Block::bordered().title(title);
    let inner = list_area(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let height = usize::from(inner.height);
    let rows = inbox_rows(app);
    if rows.is_empty() {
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
    let selected = app.inbox.selected.min(rows.len() - 1);
    let top = list_top(app.inbox.scroll, rows.len());
    for row in 0..height {
        let index = top + row;
        let Some(entry) = rows.get(index) else {
            break;
        };
        let width = usize::from(inner.width);
        let line = inbox_row_line(app, entry, width);
        let style = inbox_row_style(app, entry, index == selected);
        let y = inner.y + row as u16;
        frame.render_widget(
            Paragraph::new(line).style(style),
            Rect::new(inner.x, y, inner.width, 1),
        );
    }
}

fn inbox_row_line(app: &App, row: &InboxRow, width: usize) -> Line<'static> {
    match row {
        InboxRow::Conversation(conversation) => {
            inbox_line(conversation, Some(network_mark(app, conversation.key.network)), width)
        }
        InboxRow::App(conversation) => {
            let words = inbox_line(conversation, None, width.saturating_sub(2)).to_string();
            Line::from(text::truncate(&format!("  {words}"), width))
        }
        InboxRow::Apps(apps) => {
            let mark = if apps.open { "▾" } else { "▸" };
            let mut badge = String::new();
            if apps.mentions() > 0 {
                badge.push_str(&format!("@{} ", apps.mentions()));
            }
            if apps.unread() && badge.is_empty() {
                badge.push_str("• ");
            }
            let names = apps.names();
            let names = if names.is_empty() {
                "Apps".to_owned()
            } else {
                format!("Apps — {names}")
            };
            Line::from(text::truncate(&format!("{mark} {badge}{names}"), width))
        }
        InboxRow::AppsMore(more) => {
            Line::from(text::truncate(&format!("  Show {more} more"), width))
        }
    }
}

fn inbox_row_style(app: &App, row: &InboxRow, selected: bool) -> Style {
    let conversation = row.conversation();
    let open = conversation.is_some_and(|conversation| {
        app.open
            .as_ref()
            .is_some_and(|pane| pane.key == conversation.key)
    });
    if open {
        return Style::default()
            .fg(Color::White)
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD);
    }
    if selected && app.open.is_none() {
        return Style::default()
            .fg(Color::Black)
            .bg(Color::White)
            .add_modifier(Modifier::BOLD);
    }
    if let Some(conversation) = conversation {
        if conversation.muted {
            return Style::default().fg(Color::DarkGray);
        }
        if conversation.badge() != Badge::None {
            return Style::default().add_modifier(Modifier::BOLD);
        }
        return Style::default();
    }
    match row {
        InboxRow::Apps(apps) if apps.unread() || apps.mentions() > 0 => {
            Style::default().add_modifier(Modifier::BOLD)
        }
        InboxRow::AppsMore(_) => Style::default().fg(Color::DarkGray),
        _ => Style::default(),
    }
}



fn network_mark(app: &App, network: Network) -> (&'static str, Color) {
    (icons::mark(network, app.nerd_icons), icons::color(network))
}

/// Put before a row's title: a muted row is also dimmed, but the selection hides that.
fn row_marks(conversation: &Conversation) -> String {
    let heart = if conversation.starred { "♥ " } else { "" };
    let muted = if conversation.muted { "⊘ " } else { "" };
    format!("{heart}{muted}")
}

/// A conversation's title as the message pane heads it.
pub(crate) fn titled(conversation: &Conversation) -> String {
    let heart = if conversation.starred { " ♥" } else { "" };
    let muted = if conversation.muted { " ⊘ muted" } else { "" };
    format!("{}{heart}{muted}", conversation.title)
}

fn inbox_line(
    conversation: &Conversation,
    mark: Option<(&'static str, Color)>,
    width: usize,
) -> Line<'static> {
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
    let mut words = format!("{badge}{}{title}", row_marks(conversation));
    if !conversation.preview.is_empty() {
        words.push_str(" — ");
        words.push_str(&conversation.preview);
    }
    let Some((mark, color)) = mark else {
        return Line::from(text::truncate(&words, width));
    };
    let lead = text::display_width(mark) + 1;
    Line::from(vec![
        Span::styled(mark, Style::default().fg(color)),
        Span::raw(" "),
        Span::raw(text::truncate(&words, width.saturating_sub(lead))),
    ])
}

fn folder_name(folder: &Folder, spaces: &[Space]) -> String {
    if !folder.name.is_empty() {
        return folder.name.clone();
    }
    let names: Vec<&str> = folder
        .spaces
        .iter()
        .filter_map(|id| {
            spaces
                .iter()
                .find(|space| {
                    space.key.account == folder.key.account
                        && space.key.network == folder.key.network
                        && space.key.id == *id
                })
                .map(|space| space.name.as_str())
        })
        .take(3)
        .collect();
    if names.is_empty() {
        "Folder".to_owned()
    } else {
        names.join(", ")
    }
}

fn conversation_badge_words(conversation: &Conversation) -> String {
    let mut words = String::new();
    if conversation.mentions > 0 {
        words.push_str(&format!("@{}", conversation.mentions));
    }
    match conversation.badge() {
        Badge::None => {}
        Badge::Dot => {
            if words.is_empty() {
                words.push('•');
            }
        }
        Badge::Count(count) => {
            if conversation.mentions == 0 {
                words.push_str(&count.to_string());
            } else if count > conversation.mentions {
                words.push(' ');
                words.push_str(&count.to_string());
            }
        }
    }
    words
}

fn folder_badge_words(folder: &Folder) -> String {
    let mut words = String::new();
    if folder.mentions > 0 {
        words.push_str(&format!("@{}", folder.mentions));
    }
    if folder.unread > 0 {
        if !words.is_empty() {
            words.push(' ');
        }
        words.push_str(&folder.unread.to_string());
    }
    words
}

fn space_badge_words(space: &Space) -> String {
    if space.attention > 0 {
        space.attention.to_string()
    } else if space.unread && !space.muted {
        "•".to_owned()
    } else {
        String::new()
    }
}

fn rollup_words(rollup: Rollup) -> String {
    let mut words = String::new();
    if rollup.mentions > 0 {
        words.push_str(&format!("@{}", rollup.mentions));
    }
    if rollup.dot {
        if !words.is_empty() {
            words.push(' ');
        }
        words.push('•');
    }
    words
}

fn badge_prefix(words: &str) -> String {
    if words.is_empty() {
        String::new()
    } else {
        format!("{words} ")
    }
}

/// The visible lines of the middle pane's current view.
pub fn nav_rows(app: &App) -> Vec<NavRow> {
    let nav = &app.nav;
    match &nav.view {
        View::Inbox => Vec::new(),
        View::Home { folder, .. } => {
            let mut rows = Vec::new();
            if folder.is_none() {
                let folder_ids: HashSet<&str> = nav
                    .folders
                    .iter()
                    .map(|folder| folder.key.id.as_str())
                    .collect();
                if !nav.folders.is_empty() {
                    rows.push(NavRow::Header("Folders".to_owned()));
                    rows.extend(nav.folders.iter().cloned().map(NavRow::Folder));
                }
                let ungrouped: Vec<&Space> = nav
                    .spaces
                    .iter()
                    .filter(|space| {
                        space
                            .folder
                            .as_deref()
                            .is_none_or(|id| !folder_ids.contains(id))
                    })
                    .collect();
                if !ungrouped.is_empty() {
                    rows.push(NavRow::Header("Spaces".to_owned()));
                    rows.extend(ungrouped.into_iter().cloned().map(NavRow::Space));
                }
                if !nav.conversations.is_empty() && !rows.is_empty() {
                    rows.push(NavRow::Header("Chats".to_owned()));
                }
            }
            rows.extend(
                nav.conversations
                    .iter()
                    .cloned()
                    .map(|row| NavRow::Conversation { row, depth: 0 }),
            );
            rows
        }
        View::Folders { .. } => nav.folders.iter().cloned().map(NavRow::Folder).collect(),
        View::Spaces { folder, .. } => {
            let folder_members = folder.as_ref().and_then(|id| {
                nav.folders
                    .iter()
                    .find(|folder| folder.key.id == *id)
                    .map(|folder| &folder.spaces)
            });
            nav.spaces
                .iter()
                .filter(|space| match folder {
                    None => true,
                    Some(id) => {
                        space.folder.as_deref() == Some(id.as_str())
                            || folder_members.is_some_and(|members| members.contains(&space.key.id))
                    }
                })
                .cloned()
                .map(NavRow::Space)
                .collect()
        }
        View::Tree { space, name } => {
            let mut rows = Vec::new();
            rows.push(NavRow::Threads {
                space: space.clone(),
                name: name.clone(),
            });
            let mut groups: Vec<&Group> = nav.groups.iter().collect();
            groups.sort_by_key(|group| (group.position, group.id.as_str()));
            let known: HashSet<&str> = groups.iter().map(|group| group.id.as_str()).collect();
            let loose: Vec<&Conversation> = nav
                .conversations
                .iter()
                .filter(|row| {
                    row.group
                        .as_deref()
                        .is_none_or(|group| !known.contains(group))
                })
                .collect();
            for conversation in loose {
                rows.push(NavRow::Conversation {
                    row: conversation.clone(),
                    depth: 0,
                });
            }
            for group in groups {
                let members: Vec<&Conversation> = nav
                    .conversations
                    .iter()
                    .filter(|row| row.group.as_deref() == Some(group.id.as_str()))
                    .collect();
                if group.count == 0 && members.is_empty() {
                    continue;
                }
                let rollup = Rollup::of(members.iter().copied());
                rows.push(NavRow::Group {
                    group: group.clone(),
                    space: space.clone(),
                    rollup,
                });
                if !group.collapsed {
                    for conversation in members {
                        rows.push(NavRow::Conversation {
                            row: conversation.clone(),
                            depth: 1,
                        });
                    }
                }
            }
            rows
        }
        View::Threads { .. } | View::Topics { .. } => nav
            .conversations
            .iter()
            .cloned()
            .map(|row| NavRow::Conversation { row, depth: 0 })
            .collect(),
    }
}

fn kind_glyph(kind: ConversationKind) -> &'static str {
    match kind {
        ConversationKind::Direct => "@ ",
        ConversationKind::Group => "% ",
        ConversationKind::Channel => "# ",
        ConversationKind::Announcement => "! ",
        ConversationKind::Voice => "~ ",
        ConversationKind::Forum => "▤ ",
        ConversationKind::Thread => "↳ ",
    }
}

fn nav_row_style(app: &App, row: &NavRow, selected: bool) -> Style {
    let open = match row {
        NavRow::Conversation { row, .. } => {
            app.open.as_ref().is_some_and(|pane| pane.key == row.key)
        }
        _ => false,
    };
    if open {
        return Style::default()
            .fg(Color::White)
            .bg(Color::DarkGray)
            .add_modifier(Modifier::BOLD);
    }
    if selected && app.open.is_none() {
        return Style::default()
            .fg(Color::Black)
            .bg(Color::White)
            .add_modifier(Modifier::BOLD);
    }
    if matches!(row, NavRow::Header(_)) {
        return Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::BOLD);
    }
    let muted = match row {
        NavRow::Space(space) => space.muted,
        NavRow::Group { group, .. } => group.muted,
        NavRow::Conversation { row, .. } => row.muted,
        _ => false,
    };
    if muted {
        return Style::default().fg(Color::DarkGray);
    }
    let attention = match row {
        NavRow::Folder(folder) => folder.unread > 0 || folder.mentions > 0,
        NavRow::Space(space) => space.attention > 0 || space.unread,
        NavRow::Group { rollup, .. } => rollup.mentions > 0 || rollup.dot,
        NavRow::Conversation { row, .. } => row.badge() != Badge::None,
        _ => false,
    };
    if attention {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

fn nav_line(app: &App, row: &NavRow, width: usize) -> Line<'static> {
    let words = match row {
        NavRow::Header(label) => format!("── {label} ──"),
        NavRow::Folder(folder) => {
            let badge = folder_badge_words(folder);
            format!(
                "▸ {}{}",
                badge_prefix(&badge),
                folder_name(folder, &app.nav.spaces)
            )
        }
        NavRow::Space(space) => {
            let badge = space_badge_words(space);
            format!("▸ {}{}", badge_prefix(&badge), space.name)
        }
        NavRow::Group { group, rollup, .. } => {
            let mark = if group.collapsed { "▸" } else { "▾" };
            let name = if group.emoji.is_empty() {
                group.name.clone()
            } else {
                format!("{} {}", group.emoji, group.name)
            };
            let badge = if group.collapsed {
                rollup_words(*rollup)
            } else {
                String::new()
            };
            format!("{mark} {}{}", badge_prefix(&badge), name)
        }
        NavRow::Threads { .. } => "↳ Threads".to_owned(),
        NavRow::Conversation { row, depth } => {
            let indent = "  ".repeat(usize::from(*depth));
            let badge = conversation_badge_words(row);
            let title = if row.title.is_empty() {
                "(untitled)"
            } else {
                row.title.as_str()
            };
            format!(
                "{indent}{}{}{}{}",
                kind_glyph(row.kind),
                badge_prefix(&badge),
                row_marks(row),
                title
            )
        }
    };
    Line::from(text::truncate(&words, width))
}

fn nav_busy(app: &App) -> bool {
    match &app.nav.view {
        View::Inbox => false,
        View::Home { .. } => {
            app.nav.conv_loading || app.nav.folders_loading || app.nav.spaces_loading
        }
        View::Folders { .. } => app.nav.folders_loading || app.nav.spaces_loading,
        View::Spaces { .. } => app.nav.spaces_loading,
        View::Tree { .. } | View::Threads { .. } | View::Topics { .. } => app.nav.conv_loading,
    }
}

fn nav_empty_words(app: &App) -> String {
    if nav_busy(app) {
        return match app.connection {
            Connection::Live { .. } => "Loading…".to_owned(),
            Connection::Failed(_) => "No connection".to_owned(),
            _ => "Waiting for chatd…".to_owned(),
        };
    }
    let words = match &app.nav.view {
        View::Inbox => "No conversations",
        View::Home {
            folder: Some(_), ..
        } => "No chats in this folder",
        View::Home { .. } => "No conversations",
        View::Folders { .. } => "No folders",
        View::Spaces { .. } => "No spaces",
        View::Tree { .. } => "No channels",
        View::Threads { .. } => "No threads",
        View::Topics { .. } => "No topics",
    };
    words.to_owned()
}

fn draw_nav(frame: &mut Frame, app: &App, area: Rect) {
    let title = view_title(app);
    let block = Block::bordered().title(title);
    let inner = list_area(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let rows = nav_rows(app);
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(text::truncate(
                &nav_empty_words(app),
                usize::from(inner.width),
            ))
            .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }
    let height = usize::from(inner.height);
    let selected = app.nav.selected.min(rows.len() - 1);
    let top = list_top(app.nav.scroll, rows.len());
    for row in 0..height {
        let index = top + row;
        let Some(entry) = rows.get(index) else {
            break;
        };
        let line = nav_line(app, entry, usize::from(inner.width));
        let style = nav_row_style(app, entry, index == selected);
        let y = inner.y + row as u16;
        frame.render_widget(
            Paragraph::new(line).style(style),
            Rect::new(inner.x, y, inner.width, 1),
        );
    }
}

fn nav_height(app: &App) -> usize {
    let panes = super::panes_for(app);
    if panes.too_small {
        0
    } else {
        usize::from(list_area(panes.conversations).height)
    }
}

/// Conversation rows visible in the middle pane right now, for `Watching::rows`.
pub fn watched_rows(app: &App) -> Vec<Key> {
    if app.nav.is_inbox() {
        let height = nav_height(app);
        let rows = inbox_rows(app);
        if rows.is_empty() || height == 0 {
            return Vec::new();
        }
        let start = app.inbox.scroll.min(rows.len());
        let end = (start + height).min(rows.len());
        return rows[start..end]
            .iter()
            .filter_map(|row| row.conversation().map(|row| row.key.clone()))
            .take(ROWS_WATCHED)
            .collect();
    }
    let rows = nav_rows(app);
    let height = nav_height(app);
    if rows.is_empty() || height == 0 {
        return Vec::new();
    }
    let start = app.nav.scroll.min(rows.len());
    let end = (start + height).min(rows.len());
    rows[start..end]
        .iter()
        .filter_map(|row| match row {
            NavRow::Conversation { row, .. } => Some(row.key.clone()),
            _ => None,
        })
        .take(ROWS_WATCHED)
        .collect()
}

/// The Space whose tree is on screen, for `Watching::space`.
pub fn watched_space(app: &App) -> Option<Key> {
    match &app.nav.view {
        View::Tree { space, .. } => Some(space.clone()),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NavAnchor {
    Conversation(Key),
    Space(Key),
    Folder(Key),
    Group(String),
    Threads,
}

fn anchor_for_row(row: &NavRow) -> Option<NavAnchor> {
    match row {
        NavRow::Header(_) => None,
        NavRow::Folder(folder) => Some(NavAnchor::Folder(folder.key.clone())),
        NavRow::Space(space) => Some(NavAnchor::Space(space.key.clone())),
        NavRow::Group { group, .. } => Some(NavAnchor::Group(group.id.clone())),
        NavRow::Conversation { row, .. } => Some(NavAnchor::Conversation(row.key.clone())),
        NavRow::Threads { .. } => Some(NavAnchor::Threads),
    }
}

fn anchor_matches(row: &NavRow, anchor: &NavAnchor) -> bool {
    match (anchor_for_row(row), anchor) {
        (Some(NavAnchor::Conversation(a)), NavAnchor::Conversation(b)) => a == *b,
        (Some(NavAnchor::Space(a)), NavAnchor::Space(b)) => a == *b,
        (Some(NavAnchor::Folder(a)), NavAnchor::Folder(b)) => a == *b,
        (Some(NavAnchor::Group(a)), NavAnchor::Group(b)) => a == *b,
        (Some(NavAnchor::Threads), NavAnchor::Threads) => true,
        _ => false,
    }
}

fn nav_anchor_row(app: &App) -> Option<NavAnchor> {
    let rows = nav_rows(app);
    rows.get(app.nav.selected).and_then(anchor_for_row)
}

fn clamp_nav(app: &mut App) -> Vec<NavRow> {
    let rows = nav_rows(app);
    let selectables: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.selectable())
        .map(|(index, _)| index)
        .collect();
    if selectables.is_empty() {
        app.nav.selected = 0;
        app.nav.scroll = 0;
        return rows;
    }
    if !selectables.contains(&app.nav.selected) {
        let selected = app.nav.selected;
        app.nav.selected = selectables
            .iter()
            .copied()
            .find(|index| *index >= selected)
            .unwrap_or(*selectables.last().unwrap());
    }
    let height = nav_height(app).max(1);
    if app.nav.scroll >= rows.len() {
        app.nav.scroll = rows.len() - 1;
    }
    if app.nav.selected < app.nav.scroll {
        app.nav.scroll = app.nav.selected;
    }
    if app.nav.selected >= app.nav.scroll + height {
        app.nav.scroll = app.nav.selected + 1 - height;
    }
    rows
}

fn restore_nav_anchor(app: &mut App, anchor: Option<NavAnchor>) {
    if let Some(anchor) = anchor {
        let rows = nav_rows(app);
        if let Some(index) = rows.iter().position(|row| anchor_matches(row, &anchor)) {
            app.nav.selected = index;
        }
    }
    let _ = clamp_nav(app);
}

fn selectable_indices(rows: &[NavRow]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| row.selectable())
        .map(|(index, _)| index)
        .collect()
}

fn append_conversations(out: &mut Vec<Conversation>, page: Vec<Conversation>) {
    for row in page {
        if !out.iter().any(|known| known.key == row.key) {
            out.push(row);
        }
    }
}

fn nav_maybe_load_more(app: &mut App) {
    if app.nav.is_inbox() {
        return;
    }
    let rows = nav_rows(app);
    if rows.is_empty() || app.nav.selected + 3 < rows.len() {
        return;
    }
    let epoch = app.nav.epoch;
    match app.nav.view.clone() {
        View::Home {
            network,
            folder,
            shelf,
        } => {
            let total = usize::try_from(app.nav.total).unwrap_or(usize::MAX);
            if app.nav.conv_loaded
                && !app.nav.conv_loading
                && !app.nav.conv_loading_more
                && app.nav.conversations.len() < total
            {
                let offset = app.nav.conversations.len() as u32;
                app.nav.conv_loading_more = true;
                app.ask(
                    Tag::NavHome {
                        offset,
                        append: true,
                        epoch,
                    },
                    Request::Home {
                        network,
                        account: None,
                        folder,
                        shelf,
                        offset,
                        limit: PAGE_LIMIT,
                    },
                );
            }
        }
        View::Tree { space, .. } => {
            let total = usize::try_from(app.nav.total).unwrap_or(usize::MAX);
            if app.nav.conv_loaded
                && !app.nav.conv_loading
                && !app.nav.conv_loading_more
                && app.nav.conversations.len() < total
            {
                let offset = app.nav.conversations.len() as u32;
                app.nav.conv_loading_more = true;
                app.ask(
                    Tag::NavTree {
                        space: space.clone(),
                        offset,
                        append: true,
                        epoch,
                    },
                    Request::Tree {
                        space,
                        offset,
                        limit: TREE_PAGE,
                        peek: false,
                    },
                );
            }
        }
        View::Threads { space, .. } => {
            let total = usize::try_from(app.nav.total).unwrap_or(usize::MAX);
            if app.nav.conv_loaded
                && !app.nav.conv_loading
                && !app.nav.conv_loading_more
                && app.nav.conversations.len() < total
            {
                let offset = app.nav.conversations.len() as u32;
                app.nav.conv_loading_more = true;
                app.ask(
                    Tag::NavThreads {
                        space: space.clone(),
                        offset,
                        append: true,
                        epoch,
                    },
                    Request::Threads {
                        space,
                        offset,
                        limit: PAGE_LIMIT,
                    },
                );
            }
        }
        View::Topics { forum, .. } => {
            let total = usize::try_from(app.nav.total).unwrap_or(usize::MAX);
            if app.nav.conv_loaded
                && !app.nav.conv_loading
                && !app.nav.conv_loading_more
                && app.nav.conversations.len() < total
            {
                let offset = app.nav.conversations.len() as u32;
                app.nav.conv_loading_more = true;
                app.ask(
                    Tag::NavTopics {
                        forum: forum.clone(),
                        offset,
                        append: true,
                        epoch,
                    },
                    Request::Topics {
                        forum,
                        offset,
                        limit: PAGE_LIMIT,
                        landing: false,
                        sort: TopicSort::Activity,
                        tag: None,
                        query: None,
                    },
                );
            }
        }
        View::Inbox | View::Folders { .. } | View::Spaces { .. } => {}
    }
}

impl App {
    fn active_browse_network(&self) -> Option<Network> {
        self.nav
            .view
            .network()
            .or_else(|| emphasised_network(self))
            .or(self.inbox.network)
            .or_else(|| {
                self.numbered_networks()
                    .first()
                    .map(|(network, _)| *network)
            })
    }

    fn reset_view_data(&mut self) {
        self.nav.groups.clear();
        self.nav.conversations.clear();
        self.nav.spaces.clear();
        self.nav.folders.clear();
        self.nav.total = 0;
        self.nav.conv_loaded = false;
        self.nav.conv_loading = false;
        self.nav.conv_loading_more = false;
        self.nav.folders_loaded = false;
        self.nav.folders_loading = false;
        self.nav.spaces_loaded = false;
        self.nav.spaces_loading = false;
        self.nav.selected = 0;
        self.nav.scroll = 0;
    }

    fn start_requests(&mut self) {
        let epoch = self.nav.epoch;
        match self.nav.view.clone() {
            View::Inbox => {}
            View::Home {
                network,
                folder,
                shelf,
            } => {
                self.nav.conv_loading = true;
                self.nav.folders_loading = true;
                self.nav.spaces_loading = true;
                self.ask(
                    Tag::NavHome {
                        offset: 0,
                        append: false,
                        epoch,
                    },
                    Request::Home {
                        network,
                        account: None,
                        folder,
                        shelf,
                        offset: 0,
                        limit: PAGE_LIMIT,
                    },
                );
                self.ask(Tag::NavFolders { epoch }, Request::Folders { network });
                self.ask(
                    Tag::NavSpaces { epoch },
                    Request::Spaces {
                        network: Some(network),
                    },
                );
            }
            View::Folders { network } => {
                self.nav.folders_loading = true;
                self.nav.spaces_loading = true;
                self.ask(Tag::NavFolders { epoch }, Request::Folders { network });
                self.ask(
                    Tag::NavSpaces { epoch },
                    Request::Spaces {
                        network: Some(network),
                    },
                );
            }
            View::Spaces { network, .. } => {
                self.nav.spaces_loading = true;
                self.ask(
                    Tag::NavSpaces { epoch },
                    Request::Spaces {
                        network: Some(network),
                    },
                );
            }
            View::Tree { space, .. } => {
                self.nav.conv_loading = true;
                self.ask(
                    Tag::NavTree {
                        space: space.clone(),
                        offset: 0,
                        append: false,
                        epoch,
                    },
                    Request::Tree {
                        space,
                        offset: 0,
                        limit: TREE_PAGE,
                        peek: false,
                    },
                );
            }
            View::Threads { space, .. } => {
                self.nav.conv_loading = true;
                self.ask(
                    Tag::NavThreads {
                        space: space.clone(),
                        offset: 0,
                        append: false,
                        epoch,
                    },
                    Request::Threads {
                        space,
                        offset: 0,
                        limit: PAGE_LIMIT,
                    },
                );
            }
            View::Topics { forum, .. } => {
                self.nav.conv_loading = true;
                self.ask(
                    Tag::NavTopics {
                        forum: forum.clone(),
                        offset: 0,
                        append: false,
                        epoch,
                    },
                    Request::Topics {
                        forum,
                        offset: 0,
                        limit: PAGE_LIMIT,
                        landing: false,
                        sort: TopicSort::Activity,
                        tag: None,
                        query: None,
                    },
                );
            }
        }
    }

    fn enter_top(&mut self, view: View, now: Instant) {
        self.nav.stack.clear();
        self.enter_view(view, false, now);
    }

    fn enter_view(&mut self, view: View, push: bool, now: Instant) {
        if push && !self.nav.view.is_inbox() {
            self.nav.stack.push(self.nav.view.clone());
        }
        self.nav.epoch = self.nav.epoch.wrapping_add(1);
        self.nav.view = view;
        self.reset_view_data();
        self.start_requests();
        self.notice = None;
        self.mark_watch_dirty(now);
    }

    fn switch_to_view(&mut self, view: View, now: Instant) {
        self.nav.epoch = self.nav.epoch.wrapping_add(1);
        self.nav.view = view;
        self.reset_view_data();
        self.start_requests();
        self.notice = None;
        self.mark_watch_dirty(now);
    }

    fn refresh_view(&mut self, now: Instant) {
        if self.nav.view.is_inbox() {
            return;
        }
        self.nav.epoch = self.nav.epoch.wrapping_add(1);
        self.nav.conv_loading = false;
        self.nav.conv_loading_more = false;
        self.nav.folders_loading = false;
        self.nav.spaces_loading = false;
        self.start_requests();
        self.mark_watch_dirty(now);
    }

    /// `n`: the next signed-in network's Home; the emphasised one first from the Inbox.
    pub(crate) fn nav_browse_home(&mut self, now: Instant) -> bool {
        let numbered = self.numbered_networks();
        let Some((first, _)) = numbered.first().copied() else {
            self.notice = Some("No networks are signed in yet.".to_owned());
            return true;
        };
        let target = if self.nav.view.is_inbox() {
            emphasised_network(self)
                .or(self.inbox.network)
                .filter(|network| numbered.iter().any(|(known, _)| known == network))
                .unwrap_or(first)
        } else if let Some(current) = self.nav.view.network() {
            let position = numbered
                .iter()
                .position(|(network, _)| *network == current)
                .unwrap_or(0);
            numbered[(position + 1) % numbered.len()].0
        } else {
            emphasised_network(self).unwrap_or(first)
        };
        self.enter_top(
            View::Home {
                network: target,
                folder: None,
                shelf: Shelf::Main,
            },
            now,
        );
        true
    }

    /// A network chosen in the bar or by number while a browse view is up: that view moves to
    /// it. There is no browse view of all networks, so choosing All goes to the Inbox.
    pub(crate) fn nav_follow_network(&mut self, network: Option<Network>, now: Instant) -> bool {
        if self.nav.is_inbox() {
            return false;
        }
        let Some(network) = network else {
            return self.nav_go_inbox(now);
        };
        if self.nav.view.network() == Some(network) {
            return false;
        }
        let view = match self.nav.view {
            View::Folders { .. } => View::Folders { network },
            View::Spaces { .. } => View::Spaces { network, folder: None },
            _ => View::Home { network, folder: None, shelf: Shelf::Main },
        };
        self.enter_top(view, now);
        true
    }

    pub(crate) fn nav_browse_folders(&mut self, now: Instant) -> bool {
        let Some(network) = self.active_browse_network() else {
            return false;
        };
        self.enter_top(View::Folders { network }, now);
        true
    }

    pub(crate) fn nav_browse_spaces(&mut self, now: Instant) -> bool {
        let Some(network) = self.active_browse_network() else {
            return false;
        };
        self.enter_top(
            View::Spaces {
                network,
                folder: None,
            },
            now,
        );
        true
    }

    pub(crate) fn nav_browse_threads(&mut self, now: Instant) -> bool {
        match self.nav.view.clone() {
            View::Tree { space, name } => {
                self.enter_view(View::Threads { space, name }, true, now);
                true
            }
            View::Threads { .. } | View::Topics { .. } | View::Inbox => {
                if let Some(NavRow::Space(space)) = self.selected_nav_row() {
                    let view = View::Threads {
                        space: space.key,
                        name: space.name,
                    };
                    self.enter_view(view, true, now);
                    true
                } else {
                    false
                }
            }
            _ => {
                if let Some(NavRow::Space(space)) = self.selected_nav_row() {
                    let view = View::Threads {
                        space: space.key,
                        name: space.name,
                    };
                    self.enter_view(view, true, now);
                    true
                } else {
                    false
                }
            }
        }
    }

    pub(crate) fn nav_go_inbox(&mut self, now: Instant) -> bool {
        if self.nav.is_inbox() {
            return false;
        }
        self.nav.epoch = self.nav.epoch.wrapping_add(1);
        self.nav.view = View::Inbox;
        self.nav.stack.clear();
        self.reset_view_data();
        self.mark_watch_dirty(now);
        true
    }

    pub(crate) fn nav_back(&mut self, now: Instant) -> bool {
        if self.nav.is_inbox() {
            return false;
        }
        if let Some(previous) = self.nav.stack.pop() {
            self.switch_to_view(previous, now);
        } else {
            self.nav_go_inbox(now);
        }
        true
    }

    fn selected_nav_row(&self) -> Option<NavRow> {
        let rows = nav_rows(self);
        rows.get(self.nav.selected).cloned()
    }

    pub(crate) fn nav_select_step(&mut self, delta: isize, now: Instant) -> bool {
        let rows = nav_rows(self);
        let selectables = selectable_indices(&rows);
        if selectables.is_empty() {
            return false;
        }
        let position = selectables
            .iter()
            .position(|index| *index == self.nav.selected)
            .unwrap_or(0);
        let next = if delta >= 0 {
            position
                .saturating_add(delta as usize)
                .min(selectables.len() - 1)
        } else {
            position.saturating_sub(delta.unsigned_abs())
        };
        self.nav_select_to(selectables[next], now)
    }

    pub(crate) fn nav_select_to(&mut self, index: usize, now: Instant) -> bool {
        let rows = nav_rows(self);
        let selectables = selectable_indices(&rows);
        if selectables.is_empty() {
            return false;
        }
        let target = if index < rows.len() && rows[index].selectable() {
            index
        } else {
            selectables
                .iter()
                .copied()
                .find(|candidate| *candidate >= index)
                .unwrap_or(*selectables.last().unwrap())
        };
        let before_selected = self.nav.selected;
        let before_scroll = self.nav.scroll;
        self.nav.selected = target;
        let _ = clamp_nav(self);
        let changed = self.nav.selected != before_selected || self.nav.scroll != before_scroll;
        if changed {
            self.mark_watch_dirty(now);
        }
        nav_maybe_load_more(self);
        changed
    }

    pub(crate) fn nav_select_first(&mut self, now: Instant) -> bool {
        let rows = nav_rows(self);
        let Some(first) = selectable_indices(&rows).first().copied() else {
            return false;
        };
        self.nav_select_to(first, now)
    }

    pub(crate) fn nav_select_last(&mut self, now: Instant) -> bool {
        let rows = nav_rows(self);
        let Some(last) = selectable_indices(&rows).last().copied() else {
            return false;
        };
        self.nav_select_to(last, now)
    }

    /// Clicks one navigation row: selects it when it is selectable and opens it exactly as
    /// Enter does. Headers and empty space do nothing.
    pub(crate) fn nav_click_row(&mut self, index: usize, now: Instant) -> bool {
        let rows = nav_rows(self);
        let Some(row) = rows.get(index) else {
            return false;
        };
        if !row.selectable() {
            return false;
        }
        let moved = self.nav_select_to(index, now);
        self.nav_open_selected(now) || moved
    }

    pub(crate) fn nav_open_selected(&mut self, now: Instant) -> bool {
        let Some(row) = self.selected_nav_row() else {
            return false;
        };
        self.notice = None;
        match row {
            NavRow::Header(_) => false,
            NavRow::Conversation { row, .. } => {
                if row.kind == ConversationKind::Forum {
                    let view = View::Topics {
                        forum: row.key,
                        title: row.title,
                    };
                    self.enter_view(view, true, now);
                    true
                } else {
                    self.open_conversation(row, now);
                    true
                }
            }
            NavRow::Folder(folder) => {
                let network = folder.key.network;
                let uses_spaces = network == Network::Discord || !folder.spaces.is_empty();
                let view = if uses_spaces {
                    View::Spaces {
                        network,
                        folder: Some(folder.key.id.clone()),
                    }
                } else {
                    View::Home {
                        network,
                        folder: Some(folder.key.id.clone()),
                        shelf: Shelf::Main,
                    }
                };
                self.enter_view(view, true, now);
                true
            }
            NavRow::Space(space) => {
                let view = View::Tree {
                    space: space.key,
                    name: space.name,
                };
                self.enter_view(view, true, now);
                true
            }
            NavRow::Group { group, .. } => self.nav_toggle_group(&group.id, now),
            NavRow::Threads { space, name } => {
                self.enter_view(View::Threads { space, name }, true, now);
                true
            }
        }
    }

    pub(crate) fn nav_toggle_collapsed(&mut self, now: Instant) -> bool {
        match self.selected_nav_row() {
            Some(NavRow::Group { group, .. }) => self.nav_toggle_group(&group.id, now),
            _ => false,
        }
    }

    fn nav_toggle_group(&mut self, group_id: &str, now: Instant) -> bool {
        let View::Tree { space, .. } = self.nav.view.clone() else {
            return false;
        };
        let was_under = {
            let rows = nav_rows(self);
            rows.get(self.nav.selected).is_some_and(|row| {
                matches!(
                    row,
                    NavRow::Conversation { row, .. }
                        if row.group.as_deref() == Some(group_id)
                )
            })
        };
        let collapsed = {
            let Some(group) = self
                .nav
                .groups
                .iter_mut()
                .find(|group| group.id == group_id)
            else {
                return false;
            };
            let next = !group.collapsed;
            group.collapsed = next;
            next
        };
        self.ask(
            Tag::NavCollapse {
                space: space.clone(),
                group: group_id.to_owned(),
            },
            Request::Collapse {
                space,
                group: group_id.to_owned(),
                collapsed,
            },
        );
        if collapsed && was_under {
            let rows = nav_rows(self);
            if let Some(index) = rows
                .iter()
                .position(|row| matches!(row, NavRow::Group { group, .. } if group.id == group_id))
            {
                self.nav.selected = index;
            }
        }
        let _ = clamp_nav(self);
        self.mark_watch_dirty(now);
        true
    }

    pub(crate) fn nav_has_conversation(&self, key: &Key) -> bool {
        self.nav.conversations.iter().any(|row| row.key == *key)
    }

    pub(crate) fn nav_apply_row(&mut self, key: &Key, conversation: &Conversation) -> bool {
        if let Some(row) = self
            .nav
            .conversations
            .iter_mut()
            .find(|row| row.key == *key)
        {
            *row = conversation.clone();
            true
        } else {
            false
        }
    }

    pub(crate) fn nav_on_new_conversation(&mut self, key: &Key, now: Instant) -> bool {
        if let View::Home { network, .. } = self.nav.view {
            if network == key.network && self.nav.conv_loaded {
                self.refresh_view(now);
                return true;
            }
        }
        false
    }

    pub(crate) fn nav_changes_spaces(&mut self, account: &AccountKey, now: Instant) -> bool {
        let relevant = matches!(
            self.nav.view,
            View::Home { .. } | View::Folders { .. } | View::Spaces { .. }
        ) && self.nav.view.network() == Some(account.network);
        if relevant {
            self.refresh_view(now);
        }
        relevant
    }

    pub(crate) fn nav_changes_folders(&mut self, account: &AccountKey, now: Instant) -> bool {
        let relevant = matches!(
            self.nav.view,
            View::Home { .. } | View::Folders { .. } | View::Spaces { .. }
        ) && self.nav.view.network() == Some(account.network);
        if relevant {
            self.refresh_view(now);
        }
        relevant
    }

    pub(crate) fn nav_changes_tree(&mut self, space: &Key, now: Instant) -> bool {
        let relevant =
            matches!(&self.nav.view, View::Tree { space: viewed, .. } if viewed == space);
        if relevant {
            self.refresh_view(now);
        }
        relevant
    }

    pub(crate) fn nav_reload_if_browsing(&mut self, now: Instant) {
        if !self.nav.is_inbox() {
            self.refresh_view(now);
        }
    }

    pub(crate) fn nav_resize(&mut self, now: Instant) {
        if !self.nav.is_inbox() {
            let _ = clamp_nav(self);
            nav_maybe_load_more(self);
            self.mark_watch_dirty(now);
        }
    }

    pub(crate) fn nav_fail(&mut self, tag: &Tag) {
        match tag {
            Tag::NavHome { append, .. } => {
                if *append {
                    self.nav.conv_loading_more = false;
                } else {
                    self.nav.conv_loading = false;
                }
            }
            Tag::NavFolders { .. } => self.nav.folders_loading = false,
            Tag::NavSpaces { .. } => self.nav.spaces_loading = false,
            Tag::NavTree { append, .. }
            | Tag::NavThreads { append, .. }
            | Tag::NavTopics { append, .. } => {
                if *append {
                    self.nav.conv_loading_more = false;
                } else {
                    self.nav.conv_loading = false;
                }
            }
            Tag::NavCollapse { space, group } => {
                if matches!(&self.nav.view, View::Tree { space: viewed, .. } if viewed == space) {
                    if let Some(known) = self.nav.groups.iter_mut().find(|known| known.id == *group)
                    {
                        known.collapsed = !known.collapsed;
                    }
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nav_home_page(
        &mut self,
        offset: u32,
        append: bool,
        epoch: u64,
        conversations: Vec<Conversation>,
        total: u32,
        _counts: InboxCounts,
        now: Instant,
    ) -> bool {
        if epoch != self.nav.epoch || !matches!(self.nav.view, View::Home { .. }) {
            return false;
        }
        if append {
            if offset != u32::try_from(self.nav.conversations.len()).unwrap_or(u32::MAX) {
                return false;
            }
            self.nav.conv_loading_more = false;
            append_conversations(&mut self.nav.conversations, conversations);
        } else {
            let anchor = nav_anchor_row(self);
            self.nav.conv_loading = false;
            self.nav.conv_loaded = true;
            self.nav.conversations = conversations;
            restore_nav_anchor(self, anchor);
        }
        self.nav.total = total;
        let _ = clamp_nav(self);
        self.mark_watch_dirty(now);
        nav_maybe_load_more(self);
        true
    }

    pub(crate) fn nav_folders_page(
        &mut self,
        epoch: u64,
        folders: Vec<Folder>,
        now: Instant,
    ) -> bool {
        if epoch != self.nav.epoch
            || !matches!(self.nav.view, View::Home { .. } | View::Folders { .. })
        {
            return false;
        }
        let anchor = nav_anchor_row(self);
        self.nav.folders_loading = false;
        self.nav.folders_loaded = true;
        self.nav.folders = folders;
        restore_nav_anchor(self, anchor);
        self.mark_watch_dirty(now);
        true
    }

    pub(crate) fn nav_spaces_page(&mut self, epoch: u64, spaces: Vec<Space>, now: Instant) -> bool {
        if epoch != self.nav.epoch
            || !matches!(
                self.nav.view,
                View::Home { .. } | View::Folders { .. } | View::Spaces { .. }
            )
        {
            return false;
        }
        let anchor = nav_anchor_row(self);
        self.nav.spaces_loading = false;
        self.nav.spaces_loaded = true;
        self.nav.spaces = spaces;
        restore_nav_anchor(self, anchor);
        self.mark_watch_dirty(now);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nav_tree_page(
        &mut self,
        space: Key,
        answered: Key,
        offset: u32,
        append: bool,
        epoch: u64,
        groups: Vec<Group>,
        conversations: Vec<Conversation>,
        total: u32,
        now: Instant,
    ) -> bool {
        if epoch != self.nav.epoch || answered != space {
            return false;
        }
        if !matches!(&self.nav.view, View::Tree { space: viewed, .. } if *viewed == space) {
            return false;
        }
        if append {
            if offset != u32::try_from(self.nav.conversations.len()).unwrap_or(u32::MAX) {
                return false;
            }
            self.nav.conv_loading_more = false;
            self.nav.groups = groups;
            append_conversations(&mut self.nav.conversations, conversations);
        } else {
            let anchor = nav_anchor_row(self);
            self.nav.conv_loading = false;
            self.nav.conv_loaded = true;
            self.nav.groups = groups;
            self.nav.conversations = conversations;
            restore_nav_anchor(self, anchor);
        }
        self.nav.total = total;
        let _ = clamp_nav(self);
        self.mark_watch_dirty(now);
        nav_maybe_load_more(self);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nav_threads_page(
        &mut self,
        space: Key,
        offset: u32,
        append: bool,
        epoch: u64,
        conversations: Vec<Conversation>,
        total: u32,
        now: Instant,
    ) -> bool {
        if epoch != self.nav.epoch {
            return false;
        }
        if !matches!(&self.nav.view, View::Threads { space: viewed, .. } if *viewed == space) {
            return false;
        }
        if append {
            if offset != u32::try_from(self.nav.conversations.len()).unwrap_or(u32::MAX) {
                return false;
            }
            self.nav.conv_loading_more = false;
            append_conversations(&mut self.nav.conversations, conversations);
        } else {
            let anchor = nav_anchor_row(self);
            self.nav.conv_loading = false;
            self.nav.conv_loaded = true;
            self.nav.conversations = conversations;
            restore_nav_anchor(self, anchor);
        }
        self.nav.total = total;
        let _ = clamp_nav(self);
        self.mark_watch_dirty(now);
        nav_maybe_load_more(self);
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nav_topics_page(
        &mut self,
        forum: Key,
        offset: u32,
        append: bool,
        epoch: u64,
        conversations: Vec<Conversation>,
        total: u32,
        now: Instant,
    ) -> bool {
        if epoch != self.nav.epoch {
            return false;
        }
        if !matches!(&self.nav.view, View::Topics { forum: viewed, .. } if *viewed == forum) {
            return false;
        }
        if append {
            if offset != u32::try_from(self.nav.conversations.len()).unwrap_or(u32::MAX) {
                return false;
            }
            self.nav.conv_loading_more = false;
            append_conversations(&mut self.nav.conversations, conversations);
        } else {
            let anchor = nav_anchor_row(self);
            self.nav.conv_loading = false;
            self.nav.conv_loaded = true;
            self.nav.conversations = conversations;
            restore_nav_anchor(self, anchor);
        }
        self.nav.total = total;
        let _ = clamp_nav(self);
        self.mark_watch_dirty(now);
        nav_maybe_load_more(self);
        true
    }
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
        let mut conversation =
            Conversation::new(Key::new(&account, title), ConversationKind::Direct, title);
        conversation.unread = unread;
        conversation.preview = preview.to_owned();
        conversation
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

    #[test]
    fn bots_fold_into_apps_row_shown_only_while_unread_or_open() {
        let mut app = App::new(80, 24);
        let now = unix_now();
        let mut ines = row("ines", 0, "");
        ines.updated = now;
        let mut deploybot = row("deploybot", 2, "");
        deploybot.bot = true;
        deploybot.updated = now - 30;
        let mut ticketly = row("ticketly", 0, "");
        ticketly.bot = true;
        ticketly.updated = now - 40;
        let mut mara = row("mara", 0, "");
        mara.updated = now - 86_400;
        app.inbox.rows = vec![
            ines.clone(),
            deploybot.clone(),
            ticketly.clone(),
            mara.clone(),
        ];
        let shape = |app: &App| -> Vec<String> {
            inbox_rows(app)
                .into_iter()
                .map(|row| match row {
                    InboxRow::Conversation(row) => row.title,
                    InboxRow::Apps(apps) => format!("Apps({})", apps.names()),
                    InboxRow::App(row) => format!(".{}", row.title),
                    InboxRow::AppsMore(more) => format!("+{more}"),
                })
                .collect()
        };
        assert_eq!(
            shape(&app),
            ["ines", "Apps(deploybot, ticketly)", "mara"]
        );
        // All read: no Apps row at all until the user opens it.
        app.inbox.rows.iter_mut().for_each(|row| row.unread = 0);
        assert_eq!(shape(&app), ["ines", "mara"]);
        app.inbox.apps_open = true;
        assert_eq!(
            shape(&app),
            ["ines", "Apps(deploybot, ticketly)", ".deploybot", ".ticketly", "mara"]
        );
        // Eleven apps open: eight shown, then Show 3 more; expanding shows all.
        let mut many: Vec<Conversation> = (0..11)
            .map(|n| {
                let mut app = row(&format!("app{n}"), 1, "");
                app.bot = true;
                app.updated = now - 3 * 86_400 - n;
                app
            })
            .collect();
        let mut rows = vec![ines];
        rows.append(&mut many);
        app.inbox.rows = rows;
        assert_eq!(shape(&app).len(), 1 + 1 + 8 + 1);
        assert_eq!(shape(&app)[10], "+3");
        app.inbox.apps_all = true;
        assert_eq!(shape(&app).len(), 1 + 1 + 11);
    }

    #[test]
    fn the_list_pane_ends_with_a_link_to_the_other_view() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Discord)];
        app.inbox.loaded = true;
        app.inbox.rows = (0..40).map(|i| row(&format!("chat{i}"), 0, "")).collect();
        let area = crate::ui::panes_for(&app).conversations;
        let link = area.bottom() - 2;
        let line = |app: &App, y: u16| {
            let (_, screen) = bar_screen(app, 80, 24);
            screen.lines().nth(usize::from(y)).unwrap_or("").to_owned()
        };
        assert!(line(&app, link).contains("→ Home"), "{:?}", line(&app, link));
        assert!(line(&app, link - 1).contains("───"), "{:?}", line(&app, link - 1));
        assert_eq!(inbox_row_at(&app, area, 2, link), None, "the link is not a list row");
        assert_eq!(inbox_row_at(&app, area, 2, link - 1), None, "nor is the rule above it");

        app.update(click(2, link), now);
        assert!(!app.nav.is_inbox());
        assert!(line(&app, link).contains("→ Inbox"), "{:?}", line(&app, link));

        app.update(click(2, link), now);
        assert!(app.nav.is_inbox());
    }

    #[test]
    fn choosing_a_network_moves_home_and_folders_to_it() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Discord), account(Network::Slack)];
        app.nav_browse_home(now);
        let home = |app: &App| match &app.nav.view {
            View::Home { network, .. } => Some(*network),
            _ => None,
        };
        let active = |app: &App| {
            bar_entries(app)
                .iter()
                .filter(|entry| entry.active)
                .map(|entry| entry.target)
                .collect::<Vec<_>>()
        };
        assert_eq!(home(&app), Some(Network::Discord));
        assert_eq!(active(&app), vec![FilterTarget::Network(Network::Discord)]);

        app.set_inbox_filter(Some(Network::Slack), now);
        assert_eq!(home(&app), Some(Network::Slack));
        assert_eq!(app.inbox.network, Some(Network::Slack));
        assert_eq!(active(&app), vec![FilterTarget::Network(Network::Slack)]);

        // The same network the Inbox already filters to still moves Home.
        app.nav_browse_home(now);
        assert_eq!(home(&app), Some(Network::Discord));
        app.set_inbox_filter(Some(Network::Slack), now);
        assert_eq!(home(&app), Some(Network::Slack));

        app.nav_browse_folders(now);
        app.set_inbox_filter(Some(Network::Discord), now);
        assert_eq!(app.nav.view, View::Folders { network: Network::Discord });

        app.set_inbox_filter(None, now);
        assert!(app.nav.is_inbox(), "Home has no all-networks view");
        assert_eq!(app.inbox.network, None);
        assert_eq!(active(&app), vec![FilterTarget::All]);
    }

    #[test]
    fn inbox_title_shows_and_clicks_all_unread_filter_with_unread_count() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Discord)];
        app.inbox.counts.unread = 3;
        app.inbox.loaded = true;
        let panes = crate::ui::panes_for(&app);
        let (_, screen) = bar_screen(&app, 80, 24);
        let title_row = screen.lines().nth(1).unwrap_or("");
        assert!(title_row.contains("[All]"), "{title_row:?}");
        assert!(title_row.contains("Unread 3"), "{title_row:?}");
        let col = title_row.find("Unread 3").unwrap() as u16;
        app.update(click(col, 1), now);
        assert_eq!(app.inbox.filter, protocol::InboxFilter::Unread);
        assert_eq!(app.sidebar_area_filter_at(&panes, col, 1), Some(InboxFilterTarget::Unread));
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox {
                filter: protocol::InboxFilter::Unread,
                ..
            }
        )));
        let (_, screen) = bar_screen(&app, 80, 24);
        let title_row = screen.lines().nth(1).unwrap_or("");
        assert!(title_row.contains("[Unread 3]"), "{title_row:?}");
        let all_col = title_row.find("All").unwrap() as u16;
        assert_eq!(
            app.sidebar_area_filter_at(&panes, all_col, 1),
            Some(InboxFilterTarget::All)
        );
        app.update(click(all_col, 1), now);
        assert_eq!(app.inbox.filter, protocol::InboxFilter::All);
    }

    impl App {
        fn sidebar_area_filter_at(
            &self,
            panes: &crate::ui::Panes,
            col: u16,
            row: u16,
        ) -> Option<InboxFilterTarget> {
            inbox_filter_at(self, panes.conversations, col, row)
        }
    }

    #[test]
    fn inbox_line_shows_number_badge_title_and_preview() {
        let conversation = row("Yusuf Demirci", 3, "hello there");
        let line = inbox_line(&conversation, Some(("▲", Color::Reset)), 80);
        assert_eq!(line.to_string(), "▲ 3 Yusuf Demirci — hello there");
        assert_eq!(
            inbox_line(&conversation, Some(("▲", Color::Reset)), 10).to_string(),
            "▲ 3 Yusuf…"
        );
        assert_eq!(
            inbox_line(&conversation, None, 80).to_string(),
            "3 Yusuf Demirci — hello there"
        );
    }

    #[test]
    fn a_favourite_or_muted_row_and_its_open_title_say_so() {
        let mut conversation = row("general", 0, "");
        assert_eq!(inbox_line(&conversation, None, 80).to_string(), "general");
        assert_eq!(titled(&conversation), "general");
        conversation.starred = true;
        assert_eq!(inbox_line(&conversation, None, 80).to_string(), "♥ general");
        assert_eq!(titled(&conversation), "general ♥");
        conversation.muted = true;
        assert_eq!(inbox_line(&conversation, None, 80).to_string(), "♥ ⊘ general");
        assert_eq!(titled(&conversation), "general ♥ ⊘ muted");
    }

    #[test]
    fn network_numbers_follow_pane_order_and_titles_show_the_filter() {
        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Slack), account(Network::Discord)];
        assert_eq!(
            app.numbered_networks(),
            vec![(Network::Discord, 1), (Network::Slack, 2)]
        );
        assert_eq!(app.network_for_number(1), Some(Network::Discord));
        assert_eq!(app.network_for_number(2), Some(Network::Slack));
        assert_eq!(app.network_for_number(0), None);
        assert_eq!(inbox_title(&app), " Inbox ");
        app.inbox.network = Some(Network::Slack);
        assert_eq!(inbox_title(&app), " Inbox · ■ Slack ");
    }

    fn network_status(network: Network, link: Link) -> protocol::NetworkStatus {
        protocol::NetworkStatus { network, link }
    }

    fn bar_screen(
        app: &App,
        width: u16,
        height: u16,
    ) -> (ratatui::Terminal<ratatui::backend::TestBackend>, String) {
        use ratatui::Terminal;
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let screen = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        (terminal, screen)
    }

    fn bar_top_row(screen: &str) -> &str {
        screen.lines().next().unwrap_or("")
    }

    fn click(col: u16, row: u16) -> crate::app::Msg {
        use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
        crate::app::Msg::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn bar_shows_numbers_names_active_brackets_unread_and_state_colours() {
        use ratatui::style::Color;
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![
            account(Network::Telegram),
            account(Network::Discord),
            account(Network::Slack),
            account(Network::Tiny),
            account(Network::Mattermost),
        ];
        app.accounts[1].unread = true;
        app.accounts[4].attention = 2;
        app.networks = vec![
            network_status(Network::Telegram, Link::Connected),
            network_status(Network::Discord, Link::Connected),
            network_status(Network::Slack, Link::Offline),
            network_status(Network::Tiny, Link::Expired),
            network_status(Network::Mattermost, Link::SignedOut),
        ];
        let discord = row("General", 0, "");
        app.inbox.rows = vec![discord];
        app.inbox.loaded = true;
        app.inbox.selected = 0;
        app.inbox.network = Some(Network::Slack);

        let (terminal, screen) = bar_screen(&app, 80, 24);
        let top = bar_top_row(&screen);
        assert!(top.contains("All"), "{top:?}");
        assert!(top.contains("[■ Slack ⚠]"), "{top:?}");
        assert!(top.contains("▲ Discord •"), "{top:?}");
        assert!(top.contains("◆ Mattermost ⚠ •"), "{top:?}");
        assert!(top.contains("★ Tiny server ⚠"), "{top:?}");
        // Each network has its colour; one that is not connected is red and marked.
        let buffer = terminal.backend().buffer();
        let style_at = |needle: &str| {
            let at = top.find(needle).unwrap_or_else(|| panic!("{needle} in {top:?}"));
            let x = text::display_width(&top[..at]);
            buffer.cell((x as u16, 0)).unwrap().clone()
        };
        assert_eq!(style_at("▼ Telegram").fg, icons::color(Network::Telegram));
        let discord_cell = style_at("▲ Discord");
        assert_eq!(discord_cell.fg, icons::color(Network::Discord));
        // Discord is the highlighted Inbox row: emphasised, but not the active filter.
        assert!(discord_cell.modifier.contains(Modifier::UNDERLINED));
        assert!(discord_cell.modifier.contains(Modifier::BOLD));
        assert_ne!(discord_cell.bg, Color::DarkGray);
        let slack_cell = style_at("■ Slack");
        assert_eq!(slack_cell.fg, Color::Red);
        assert_eq!(slack_cell.bg, Color::DarkGray);
        assert!(!slack_cell.modifier.contains(Modifier::UNDERLINED));
        assert_eq!(style_at("★ Tiny").fg, Color::Red);
        assert_eq!(style_at("◆ Mattermost").fg, Color::Red);
        // The highlighted network moves with the Inbox cursor and the open conversation.
        app.update(
            Msg::Key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('1'),
                KeyModifiers::NONE,
            )),
            Instant::now(),
        );
        assert_eq!(app.inbox.network, Some(Network::Telegram));
    }

    #[test]
    fn clicking_bar_entries_applies_the_same_filter_as_the_number_keys() {
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.focus = crate::app::FocusState::Focused;
        app.accounts = vec![
            account(Network::Discord),
            account(Network::Slack),
            account(Network::Tiny),
        ];
        app.networks = vec![
            network_status(Network::Discord, Link::Connected),
            network_status(Network::Slack, Link::Connected),
            network_status(Network::Tiny, Link::Connected),
        ];
        app.accounts[0].unread = true;

        let (_, screen) = bar_screen(&app, 80, 24);
        let top = bar_top_row(&screen).to_owned();
        let now = Instant::now();
        let col_of = |needle: &str| {
            let at = top.find(needle).unwrap_or_else(|| panic!("{needle} in {top:?}"));
            text::display_width(&top[..at]) as u16
        };
        let slack_col = col_of("Slack");
        app.update(click(slack_col, 0), now);
        assert_eq!(app.inbox.network, Some(Network::Slack));
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox {
                network: Some(Network::Slack),
                ..
            }
        )));
        // The redraw brackets and highlights Slack; clicking the active one changes nothing.
        let (_, screen) = bar_screen(&app, 80, 24);
        let top = bar_top_row(&screen).to_owned();
        assert!(top.contains("[■ Slack]"), "{top:?}");
        let slack_col = text::display_width(&top[..top.find("Slack").unwrap()]) as u16;
        app.update(click(slack_col, 0), now);
        assert_eq!(app.inbox.network, Some(Network::Slack));
        assert!(app.drain_requests().is_empty());
        // 0 All clears the filter.
        let all_col = text::display_width(&top[..top.find("All").unwrap()]) as u16;
        app.update(click(all_col, 0), now);
        assert_eq!(app.inbox.network, None);
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            ask.request,
            Request::Inbox { network: None, .. }
        )));
    }

    #[test]
    fn narrow_bar_shortens_names_without_overlap_and_every_entry_stays_clickable() {
        let mut app = App::new(48, 12);
        app.connection = Connection::Live { started: 1 };
        app.focus = crate::app::FocusState::Focused;
        app.accounts = Network::ALL
            .into_iter()
            .map(account)
            .collect();
        for account in &mut app.accounts {
            account.unread = true;
        }
        app.networks = Network::ALL
            .into_iter()
            .map(|network| network_status(network, Link::Connected))
            .collect();
        app.inbox.network = Some(Network::Discord);

        let (_, screen) = bar_screen(&app, 48, 12);
        let top = bar_top_row(&screen).to_owned();
        for network in Network::ALL {
            let mark = icons::mark(network, false);
            assert!(top.contains(mark), "{mark} missing in {top:?}");
        }
        assert!(top.contains("[▲"), "{top:?}");

        let panes = crate::ui::panes_for(&app);
        let cells = bar_cells(&app, panes.bar);
        assert_eq!(cells.len(), 9);
        assert!(cells.iter().all(|cell| cell.rect.width > 0));
        for pair in cells.windows(2) {
            assert!(pair[0].rect.right() <= pair[1].rect.x, "{top:?}");
        }
        assert!(cells.last().unwrap().rect.right() <= 48);
        // Every entry can be hit at its drawn column, including the last one.
        let now = Instant::now();
        let mut targets = vec![FilterTarget::All];
        targets.extend(
            Network::ALL
                .into_iter()
                .map(FilterTarget::Network),
        );
        for target in targets {
            let panes = crate::ui::panes_for(&app);
            let cells = bar_cells(&app, panes.bar);
            let cell = cells
                .iter()
                .find(|cell| cell.target == target)
                .expect("entry present after the filter changed");
            let col = cell.rect.x + cell.rect.width / 2;
            assert_eq!(bar_at(&app, panes.bar, col, 0), Some(target));
            let expected = match target {
                FilterTarget::All => None,
                FilterTarget::Network(network) => Some(network),
            };
            app.update(click(col, 0), now);
            assert_eq!(app.inbox.network, expected);
        }
        // Every width keeps all nine entries within the bar without overlap.
        for width in 48..=200u16 {
            app.width = width;
            let panes = crate::ui::panes_for(&app);
            let cells = bar_cells(&app, panes.bar);
            assert_eq!(cells.len(), 9, "width {width}");
            assert!(cells.iter().all(|cell| cell.rect.width > 0), "width {width}");
            for pair in cells.windows(2) {
                assert!(
                    pair[0].rect.right() <= pair[1].rect.x,
                    "overlap at width {width}"
                );
            }
            assert!(
                cells.last().unwrap().rect.right() <= width,
                "overflow at width {width}"
            );
        }
        // At wider widths the names come back while still fitting the whole bar.
        app.update(crate::app::Msg::Resize(120, 24), now);
        let (_, screen) = bar_screen(&app, 120, 24);
        let top = bar_top_row(&screen).to_owned();
        assert!(top.contains("Mattermost •"), "{top:?}");
        assert!(top.contains("Telegram"), "{top:?}");
    }

    #[test]
    fn networks_emphasise_the_highlighted_or_open_conversation() {
        use crate::app::{Msg, OpenConversation};
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::time::Instant;

        let mut app = App::new(80, 24);
        app.accounts = vec![account(Network::Discord), account(Network::Slack)];
        app.networks = vec![
            network_status(Network::Discord, Link::Connected),
            network_status(Network::Slack, Link::Connected),
        ];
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
        let entries = bar_entries(&app);
        let find = |network| {
            entries
                .iter()
                .find(|entry| entry.target == FilterTarget::Network(network))
                .unwrap()
        };
        let focused = bar_entry_style(find(Network::Discord));
        let rest = bar_entry_style(find(Network::Slack));
        assert!(focused.add_modifier.contains(Modifier::BOLD));
        assert!(focused.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(focused.fg, Some(icons::color(Network::Discord)));
        assert!(!rest.add_modifier.contains(Modifier::BOLD));
        assert_eq!(rest.fg, Some(icons::color(Network::Slack)));

        let now = Instant::now();
        app.update(
            Msg::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE)),
            now,
        );
        assert_eq!(app.inbox.selected, 1);
        assert_eq!(emphasised_network(&app), Some(Network::Slack));
        let entries = bar_entries(&app);
        let find = |network| {
            entries
                .iter()
                .find(|entry| entry.target == FilterTarget::Network(network))
                .unwrap()
        };
        assert!(bar_entry_style(find(Network::Slack))
            .add_modifier
            .contains(Modifier::UNDERLINED));
        assert!(!bar_entry_style(find(Network::Discord))
            .add_modifier
            .contains(Modifier::UNDERLINED));

        app.open = Some(OpenConversation {
            key: discord.key.clone(),
            row: discord,
            root: None,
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
        let entries = bar_entries(&app);
        let find = |network| {
            entries
                .iter()
                .find(|entry| entry.target == FilterTarget::Network(network))
                .unwrap()
        };
        assert!(bar_entry_style(find(Network::Discord))
            .add_modifier
            .contains(Modifier::UNDERLINED));
        assert!(!bar_entry_style(find(Network::Slack))
            .add_modifier
            .contains(Modifier::UNDERLINED));
    }

    // --- Phase 2 navigation tests ---

    use crate::app::Msg;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use protocol::Response;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn conversation(
        account: &AccountKey,
        id: &str,
        kind: ConversationKind,
        title: &str,
    ) -> Conversation {
        Conversation::new(Key::new(account, id), kind, title)
    }

    fn test_app() -> App {
        let mut app = App::new(80, 24);
        app.connection = Connection::Live { started: 1 };
        app.accounts = vec![account(Network::Discord), account(Network::Telegram)];
        app.inbox.network = Some(Network::Discord);
        app
    }

    fn answer(app: &mut App, tag: Tag, response: Response, now: Instant) -> bool {
        app.update(
            Msg::Answer {
                tag,
                result: Ok(Box::new(response)),
            },
            now,
        )
    }

    fn request_kind(
        requests: &[crate::app::Ask],
        wanted: impl Fn(&Request) -> bool,
    ) -> Option<Request> {
        requests
            .iter()
            .find(|ask| wanted(&ask.request))
            .map(|ask| ask.request.clone())
    }

    #[test]
    fn home_requests_home_folders_and_spaces_and_shows_badges() {
        let now = Instant::now();
        let mut app = test_app();
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        app.update(Msg::Key(key(KeyCode::Char('n'))), now);
        let requests = app.drain_requests();
        assert!(matches!(
            request_kind(&requests, |r| matches!(r, Request::Home { .. })),
            Some(Request::Home {
                network: Network::Discord,
                folder: None,
                shelf: Shelf::Main,
                offset: 0,
                ..
            })
        ));
        assert!(matches!(
            request_kind(&requests, |r| matches!(
                r,
                Request::Folders {
                    network: Network::Discord
                }
            )),
            Some(Request::Folders { .. })
        ));
        assert!(matches!(
            request_kind(&requests, |r| matches!(
                r,
                Request::Spaces {
                    network: Some(Network::Discord)
                }
            )),
            Some(Request::Spaces { .. })
        ));
        let epoch = app.nav.epoch;
        let home_tag = requests
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavHome { .. }))
            .unwrap()
            .tag
            .clone();
        let folders_tag = requests
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavFolders { .. }))
            .unwrap()
            .tag
            .clone();
        let spaces_tag = requests
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavSpaces { .. }))
            .unwrap()
            .tag
            .clone();

        let mut dm = conversation(&discord, "dm1", ConversationKind::Direct, "Yusuf");
        dm.unread = 4;
        answer(
            &mut app,
            home_tag,
            Response::Conversations {
                conversations: vec![dm],
                total: 1,
                counts: InboxCounts::default(),
            },
            now,
        );
        let mut folder = Folder {
            key: Key::new(&discord, "family"),
            name: "Family".into(),
            position: 0,
            color: None,
            spaces: Vec::new(),
            unread: 2,
            mentions: 1,
        };
        folder.mentions = 1;
        answer(
            &mut app,
            folders_tag,
            Response::Folders {
                folders: vec![folder],
            },
            now,
        );
        let mut space = Space {
            key: Key::new(&discord, "s1"),
            name: "Driftwood".into(),
            icon: None,
            position: 0,
            attention: 3,
            unread: true,
            folder: None,
            muted: false,
            hide_muted: false,
            can_create_channels: false,
            can_create_invites: false,
            opt_in_channels: false,
            rights: Default::default(),
            can_manage_webhooks: false,
            can_manage_guild: false,
            can_manage_expressions: false,
        };
        space.attention = 3;
        answer(
            &mut app,
            spaces_tag,
            Response::Spaces {
                spaces: vec![space],
            },
            now,
        );
        assert_eq!(app.nav.epoch, epoch);
        let drawn = nav_rows(&app);
        let lines: Vec<String> = drawn
            .iter()
            .map(|row| nav_line(&app, row, 40).to_string())
            .collect();
        assert_eq!(lines[0], "── Folders ──");
        assert_eq!(lines[1], "▸ @1 2 Family");
        assert_eq!(lines[2], "── Spaces ──");
        assert_eq!(lines[3], "▸ 3 Driftwood");
        assert_eq!(lines[4], "── Chats ──");
        assert_eq!(lines[5], "@ 4 Yusuf");
        // Selection skips headers: going to the top lands on the folder, not the header.
        app.nav_select_first(now);
        assert_eq!(app.nav.selected, 1);
        assert!(matches!(
            nav_rows(&app)[app.nav.selected],
            NavRow::Folder(_)
        ));
    }

    #[test]
    fn folder_and_space_drill_in_and_back_returns() {
        let now = Instant::now();
        let mut app = test_app();
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        app.nav.view = View::Folders {
            network: Network::Discord,
        };
        app.nav.folders_loaded = true;
        app.nav.folders = vec![Folder {
            key: Key::new(&discord, "nature"),
            name: "Nature".into(),
            position: 0,
            color: None,
            spaces: vec!["s1".into()],
            unread: 1,
            mentions: 0,
        }];
        let _ = clamp_nav(&mut app);
        app.update(Msg::Key(key(KeyCode::Enter)), now);
        assert!(matches!(
            app.nav.view,
            View::Spaces {
                network: Network::Discord,
                folder: Some(ref id)
            } if id == "nature"
        ));
        let asks = app.drain_requests();
        assert!(matches!(
            request_kind(&asks, |r| matches!(
                r,
                Request::Spaces {
                    network: Some(Network::Discord)
                }
            )),
            Some(Request::Spaces { .. })
        ));
        let spaces_tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavSpaces { .. }))
            .unwrap()
            .tag
            .clone();
        let space = Space {
            key: Key::new(&discord, "s2"),
            name: "Elsewhere".into(),
            icon: None,
            position: 0,
            attention: 0,
            unread: false,
            folder: Some("nature".into()),
            muted: false,
            hide_muted: false,
            can_create_channels: false,
            can_create_invites: false,
            opt_in_channels: false,
            rights: Default::default(),
            can_manage_webhooks: false,
            can_manage_guild: false,
            can_manage_expressions: false,
        };
        answer(
            &mut app,
            spaces_tag,
            Response::Spaces {
                spaces: vec![space],
            },
            now,
        );
        let rows = nav_rows(&app);
        assert_eq!(rows.len(), 1);
        app.update(Msg::Key(key(KeyCode::Enter)), now);
        assert!(matches!(
            app.nav.view,
            View::Tree { ref space, .. } if space.id == "s2"
        ));
        let asks = app.drain_requests();
        assert!(matches!(
            request_kind(
                &asks,
                |r| matches!(r, Request::Tree { space, offset: 0, limit: TREE_PAGE, peek: false } if space.id == "s2")
            ),
            Some(Request::Tree { .. })
        ));
        app.update(Msg::Key(key(KeyCode::Esc)), now);
        assert!(matches!(app.nav.view, View::Spaces { .. }));
        app.update(Msg::Key(key(KeyCode::Esc)), now);
        assert!(matches!(app.nav.view, View::Folders { .. }));
        app.update(Msg::Key(key(KeyCode::Esc)), now);
        assert!(app.nav.is_inbox());
    }

    #[test]
    fn telegram_folder_opens_home_with_that_folder() {
        let now = Instant::now();
        let mut app = test_app();
        let telegram = AccountKey {
            network: Network::Telegram,
            account: "1".into(),
        };
        app.nav.view = View::Folders {
            network: Network::Telegram,
        };
        app.nav.folders_loaded = true;
        app.nav.folders = vec![Folder {
            key: Key::new(&telegram, "work"),
            name: "Work".into(),
            position: 0,
            color: None,
            spaces: Vec::new(),
            unread: 1,
            mentions: 0,
        }];
        let _ = clamp_nav(&mut app);
        app.update(Msg::Key(key(KeyCode::Enter)), now);
        assert!(matches!(
            app.nav.view,
            View::Home { network: Network::Telegram, folder: Some(ref id), .. } if id == "work"
        ));
        let asks = app.drain_requests();
        assert!(matches!(
            request_kind(
                &asks,
                |r| matches!(r, Request::Home { network: Network::Telegram, folder: Some(id), .. } if id == "work")
            ),
            Some(Request::Home { .. })
        ));
    }

    #[test]
    fn tree_shows_groups_badges_collapse_and_paging() {
        let now = Instant::now();
        let mut app = test_app();
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let space_key = Key::new(&discord, "s1");
        app.update(Msg::Key(key(KeyCode::Char('s'))), now);
        let asks = app.drain_requests();
        assert!(matches!(
            request_kind(&asks, |r| matches!(r, Request::Spaces { .. })),
            Some(Request::Spaces { .. })
        ));
        let spaces_tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavSpaces { .. }))
            .unwrap()
            .tag
            .clone();
        answer(
            &mut app,
            spaces_tag,
            Response::Spaces {
                spaces: vec![Space {
                    key: space_key.clone(),
                    name: "Driftwood".into(),
                    icon: None,
                    position: 0,
                    attention: 0,
                    unread: false,
                    folder: None,
                    muted: false,
                    hide_muted: false,
                    can_create_channels: false,
                    can_create_invites: false,
                    opt_in_channels: false,
                    rights: Default::default(),
                    can_manage_webhooks: false,
                    can_manage_guild: false,
                    can_manage_expressions: false,
                }],
            },
            now,
        );
        let _ = clamp_nav(&mut app);
        app.update(Msg::Key(key(KeyCode::Char('t'))), now);
        // `t` opens Threads for the Space under the cursor, not the tree.
        assert!(matches!(app.nav.view, View::Threads { .. }));
        app.update(Msg::Key(key(KeyCode::Esc)), now);
        assert!(matches!(app.nav.view, View::Spaces { .. }));
        let asks = app.drain_requests();
        let back_spaces_tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavSpaces { .. }))
            .expect("spaces requested again on back")
            .tag
            .clone();
        let back_space = Space {
            key: space_key.clone(),
            name: "Driftwood".into(),
            icon: None,
            position: 0,
            attention: 0,
            unread: false,
            folder: None,
            muted: false,
            hide_muted: false,
            can_create_channels: false,
            can_create_invites: false,
            opt_in_channels: false,
            rights: Default::default(),
            can_manage_webhooks: false,
            can_manage_guild: false,
            can_manage_expressions: false,
        };
        answer(
            &mut app,
            back_spaces_tag,
            Response::Spaces {
                spaces: vec![back_space],
            },
            now,
        );
        let _ = clamp_nav(&mut app);
        app.update(Msg::Key(key(KeyCode::Enter)), now);
        assert!(matches!(app.nav.view, View::Tree { ref space, .. } if *space == space_key));
        let asks = app.drain_requests();
        let tree_tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavTree { .. }))
            .unwrap()
            .tag
            .clone();

        let mut general = conversation(&discord, "general", ConversationKind::Channel, "general");
        general.space = Some("s1".into());
        general.group = Some("text".into());
        general.unread = 1;
        let mut design = conversation(&discord, "design", ConversationKind::Channel, "design");
        design.space = Some("s1".into());
        design.group = Some("text".into());
        design.mentions = 2;
        let mut voice = conversation(&discord, "lounge", ConversationKind::Voice, "lounge");
        voice.space = Some("s1".into());
        voice.group = Some("voice".into());
        answer(
            &mut app,
            tree_tag,
            Response::Tree {
                space: space_key.clone(),
                groups: vec![
                    Group {
                        id: "text".into(),
                        name: "Text".into(),
                        position: 0,
                        collapsed: false,
                        kind: Default::default(),
                        count: 2,
                        muted: false,
                        unread_only: false,
                        emoji: String::new(),
                        sort: String::new(),
                    },
                    Group {
                        id: "voice".into(),
                        name: "Voice".into(),
                        position: 1,
                        collapsed: false,
                        kind: Default::default(),
                        count: 1,
                        muted: true,
                        unread_only: false,
                        emoji: String::new(),
                        sort: String::new(),
                    },
                ],
                conversations: vec![general, design, voice],
                total: 3,
            },
            now,
        );
        let rows = nav_rows(&app);
        assert!(matches!(rows[0], NavRow::Threads { .. }));
        let lines: Vec<String> = rows
            .iter()
            .map(|row| nav_line(&app, row, 40).to_string())
            .collect();
        assert_eq!(lines[0], "↳ Threads");
        assert_eq!(lines[1], "▾ Text");
        assert_eq!(lines[2], "  # • general");
        assert_eq!(lines[3], "  # @2 design");
        assert_eq!(lines[4], "▾ Voice");
        assert_eq!(lines[5], "  ~ lounge");

        // Move to the Text group and toggle it closed with space.
        app.update(Msg::Key(key(KeyCode::Char('j'))), now);
        assert!(matches!(app.selected_nav_row(), Some(NavRow::Group { .. })));
        app.update(Msg::Key(key(KeyCode::Char(' '))), now);
        let asks = app.drain_requests();
        assert!(matches!(
            request_kind(
                &asks,
                |r| matches!(r, Request::Collapse { space, group, collapsed: true } if *space == space_key && group == "text")
            ),
            Some(Request::Collapse { .. })
        ));
        let rows = nav_rows(&app);
        let lines: Vec<String> = rows
            .iter()
            .map(|row| nav_line(&app, row, 40).to_string())
            .collect();
        assert_eq!(lines[1], "▸ @2 • Text");
        assert!(lines.iter().all(|line| !line.contains("general")));
    }

    #[test]
    fn tree_pages_with_the_tree_limit_and_appends() {
        let now = Instant::now();
        let mut app = test_app();
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let space = Key::new(&discord, "s1");
        app.nav.view = View::Tree {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        app.nav.epoch = 7;
        app.nav.conv_loaded = true;
        app.nav.conversations = (0..500)
            .map(|n| {
                conversation(
                    &discord,
                    &format!("c{n}"),
                    ConversationKind::Channel,
                    &format!("c{n}"),
                )
            })
            .collect();
        app.nav.total = 700;
        app.nav.selected = 499;
        let _ = clamp_nav(&mut app);
        nav_maybe_load_more(&mut app);
        let asks = app.drain_requests();
        assert!(matches!(
            request_kind(
                &asks,
                |r| matches!(r, Request::Tree { space: s, offset: 500, limit: 500, peek: false } if *s == space)
            ),
            Some(Request::Tree { .. })
        ));
        let tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavTree { .. }))
            .unwrap()
            .tag
            .clone();
        let more: Vec<Conversation> = (500..700)
            .map(|n| {
                conversation(
                    &discord,
                    &format!("c{n}"),
                    ConversationKind::Channel,
                    &format!("c{n}"),
                )
            })
            .collect();
        answer(
            &mut app,
            tag,
            Response::Tree {
                space,
                groups: Vec::new(),
                conversations: more,
                total: 700,
            },
            now,
        );
        assert_eq!(app.nav.conversations.len(), 700);
        assert!(app.nav.conversations.iter().any(|row| row.key.id == "c699"));
    }

    #[test]
    fn thread_and_topic_lists_page_and_open_in_the_message_pane() {
        let now = Instant::now();
        let mut app = test_app();
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let space = Key::new(&discord, "s1");
        let forum = Key::new(&discord, "forum1");
        // Threads.
        app.nav.view = View::Threads {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        app.nav.epoch = 3;
        app.nav.conv_loaded = true;
        app.nav.total = 250;
        app.nav.selected = 199;
        app.nav.conversations = (0..200)
            .map(|n| {
                conversation(
                    &discord,
                    &format!("t{n}"),
                    ConversationKind::Thread,
                    &format!("Thread {n}"),
                )
            })
            .collect();
        let _ = clamp_nav(&mut app);
        nav_maybe_load_more(&mut app);
        let asks = app.drain_requests();
        assert!(matches!(
            request_kind(
                &asks,
                |r| matches!(r, Request::Threads { space: s, offset: 200, limit: PAGE_LIMIT } if *s == space)
            ),
            Some(Request::Threads { .. })
        ));
        let tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavThreads { .. }))
            .unwrap()
            .tag
            .clone();
        let page: Vec<Conversation> = (200..250)
            .map(|n| {
                conversation(
                    &discord,
                    &format!("t{n}"),
                    ConversationKind::Thread,
                    &format!("Thread {n}"),
                )
            })
            .collect();
        answer(
            &mut app,
            tag,
            Response::Conversations {
                conversations: page,
                total: 250,
                counts: InboxCounts::default(),
            },
            now,
        );
        assert_eq!(app.nav.conversations.len(), 250);

        // Opening a thread opens its conversation in the message pane.
        app.update(Msg::Key(key(KeyCode::Enter)), now);
        let open_key = {
            let open = app.open.as_ref().expect("thread open in the message pane");
            assert_eq!(open.key.id, "t199");
            assert_eq!(open.row.kind, ConversationKind::Thread);
            open.key.clone()
        };
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: protocol::Page::Newest, .. } if *conversation == open_key
        )));

        // A forum opens its Topics list, then a topic opens in the message pane.
        app.open = None;
        app.nav.view = View::Tree {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        app.nav.epoch = 4;
        app.nav.conv_loaded = true;
        let mut forum_row = conversation(&discord, "forum1", ConversationKind::Forum, "Forum");
        forum_row.space = Some("s1".into());
        app.nav.conversations = vec![forum_row];
        let _ = clamp_nav(&mut app);
        app.update(Msg::Key(key(KeyCode::Char('j'))), now);
        app.update(Msg::Key(key(KeyCode::Enter)), now);
        assert!(matches!(app.nav.view, View::Topics { forum: ref f, .. } if *f == forum));
        assert!(
            app.open.is_none(),
            "forum opens its topic list, not a message pane"
        );
        let asks = app.drain_requests();
        assert!(matches!(
            request_kind(
                &asks,
                |r| matches!(r, Request::Topics { forum: f, offset: 0, landing: false, sort: TopicSort::Activity, .. } if *f == forum)
            ),
            Some(Request::Topics { .. })
        ));
        let tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::NavTopics { .. }))
            .unwrap()
            .tag
            .clone();
        let topic = {
            let mut row = conversation(&discord, "topic1", ConversationKind::Thread, "Topic one");
            row.title = "Topic one".into();
            row
        };
        answer(
            &mut app,
            tag,
            Response::Conversations {
                conversations: vec![topic],
                total: 1,
                counts: InboxCounts::default(),
            },
            now,
        );
        app.update(Msg::Key(key(KeyCode::Enter)), now);
        assert_eq!(app.open.as_ref().unwrap().key.id, "topic1");
    }

    #[test]
    fn watching_space_and_rows_follow_the_tree_on_screen() {
        let now = Instant::now();
        let mut app = test_app();
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let space = Key::new(&discord, "s1");
        app.nav.view = View::Tree {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        app.nav.epoch = 1;
        app.nav.conv_loaded = true;
        let mut general = conversation(&discord, "general", ConversationKind::Channel, "general");
        general.space = Some("s1".into());
        general.group = Some("text".into());
        app.nav.groups = vec![Group {
            id: "text".into(),
            name: "Text".into(),
            position: 0,
            collapsed: false,
            kind: Default::default(),
            count: 1,
            muted: false,
            unread_only: false,
            emoji: String::new(),
            sort: String::new(),
        }];
        app.nav.conversations = vec![general.clone()];
        let _ = clamp_nav(&mut app);
        assert_eq!(watched_space(&app), Some(space.clone()));
        assert_eq!(watched_rows(&app), vec![general.key.clone()]);
        app.nav.groups[0].collapsed = true;
        let _ = clamp_nav(&mut app);
        assert!(
            watched_rows(&app).is_empty(),
            "collapsed children are not on screen"
        );
        app.nav.view = View::Inbox;
        assert_eq!(watched_space(&app), None);

        // Watch updates carry the space and visible rows.
        app.nav.view = View::Tree {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        app.nav.groups[0].collapsed = false;
        let _ = clamp_nav(&mut app);
        app.mark_watch_dirty(now);
        app.on_timer(now + crate::app::WATCH_LATEST + std::time::Duration::from_secs(1));
        let watch = app
            .drain_requests()
            .into_iter()
            .find_map(|ask| match ask.request {
                Request::Watch(watching) => Some(watching),
                _ => None,
            })
            .expect("watch sent");
        assert_eq!(watch.space, Some(space));
        assert_eq!(watch.rows, vec![general.key]);
    }

    #[test]
    fn browser_views_do_not_mark_read_until_a_conversation_is_open_and_visible() {
        let now = Instant::now();
        let mut app = test_app();
        app.update(Msg::Focus(true), now);
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let space = Key::new(&discord, "s1");
        app.nav.view = View::Threads {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        app.nav.epoch = 1;
        app.nav.conv_loaded = true;
        app.nav.conversations = vec![conversation(
            &discord,
            "t1",
            ConversationKind::Thread,
            "Thread one",
        )];
        let _ = clamp_nav(&mut app);
        let _ = app.drain_requests();
        // Selecting in the list marks nothing read; no conversation is open.
        app.update(Msg::Key(key(KeyCode::Char('j'))), now);
        assert!(app
            .drain_requests()
            .iter()
            .all(|ask| !matches!(ask.tag, Tag::MarkRead { .. })));
        // Opening sends Messages; MarkRead still waits for a visible sent message.
        app.update(Msg::Key(key(KeyCode::Enter)), now);
        let asks = app.drain_requests();
        assert!(asks
            .iter()
            .all(|ask| !matches!(ask.tag, Tag::MarkRead { .. })));
        let key = app.open.as_ref().unwrap().key.clone();
        let tag = asks
            .iter()
            .find(|ask| matches!(ask.tag, Tag::MessagesNewest { .. }))
            .unwrap()
            .tag
            .clone();
        answer(
            &mut app,
            tag,
            Response::Messages {
                conversation: key.clone(),
                messages: vec![protocol::Message::plain("m1", "Ada", "reply", 1, false)],
                last_read: None,
                older: false,
                newer: false,
            },
            now,
        );
        let asks = app.drain_requests();
        assert!(asks
            .iter()
            .any(|ask| matches!(&ask.tag, Tag::MarkRead { key: k, message_id } if *k == key && message_id == "m1")));
    }

    #[test]
    fn open_key_opens_a_known_row_and_asks_for_an_unknown_one() {
        let now = Instant::now();
        let mut app = test_app();
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let row = conversation(&discord, "c1", ConversationKind::Channel, "general");
        app.nav.conversations = vec![row.clone()];
        app.open_key(row.key.clone(), now);
        let open = app.open.as_ref().unwrap();
        assert_eq!(open.key, row.key);
        assert_eq!(open.row.title, "general");
        let asks = app.drain_requests();
        assert!(asks.iter().all(|ask| !matches!(ask.tag, Tag::Row { .. })));
        assert!(asks
            .iter()
            .any(|ask| matches!(ask.tag, Tag::MessagesNewest { .. })));

        let unknown = Key::new(&discord, "c9");
        app.open_key(unknown.clone(), now);
        let asks = app.drain_requests();
        assert!(asks
            .iter()
            .any(|ask| matches!(&ask.tag, Tag::Row { key } if *key == unknown)));
        assert!(app.open.as_ref().is_some_and(|pane| pane.key == unknown));
    }

    #[test]
    fn nav_renders_in_the_middle_pane_with_badges() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let now = Instant::now();
        let mut app = test_app();
        let discord = AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        app.nav.view = View::Home {
            network: Network::Discord,
            folder: None,
            shelf: Shelf::Main,
        };
        app.nav.folders_loaded = true;
        app.nav.spaces_loaded = true;
        app.nav.conv_loaded = true;
        app.nav.folders = vec![Folder {
            key: Key::new(&discord, "work"),
            name: "Work".into(),
            position: 0,
            color: None,
            spaces: Vec::new(),
            unread: 2,
            mentions: 1,
        }];
        app.nav.spaces = vec![Space {
            key: Key::new(&discord, "s1"),
            name: "Driftwood".into(),
            icon: None,
            position: 0,
            attention: 3,
            unread: true,
            folder: None,
            muted: false,
            hide_muted: false,
            can_create_channels: false,
            can_create_invites: false,
            opt_in_channels: false,
            rights: Default::default(),
            can_manage_webhooks: false,
            can_manage_guild: false,
            can_manage_expressions: false,
        }];
        let mut dm = conversation(&discord, "dm1", ConversationKind::Direct, "Yusuf");
        dm.unread = 4;
        app.nav.conversations = vec![dm];
        let _ = clamp_nav(&mut app);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let screen: String = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("Home · ▲ Discord"), "{screen}");
        assert!(
            screen.contains("Family") || screen.contains("Work"),
            "{screen}"
        );
        assert!(screen.contains("@1 2 Work"), "{screen}");
        assert!(screen.contains("3 Driftwood"), "{screen}");
        assert!(screen.contains("@ 4 Yusuf"), "{screen}");
        let _ = now;
    }

    #[test]
    fn click_on_a_nav_row_selects_and_opens_it_like_enter() {
        let now = Instant::now();
        let mut app = test_app();
        let discord = app.accounts[0].key.clone();
        let space = Key::new(&discord, "s1");
        app.nav.view = View::Threads {
            space: space.clone(),
            name: "Driftwood".into(),
        };
        app.nav.epoch = 1;
        app.nav.conv_loaded = true;
        app.nav.conversations = vec![
            conversation(&discord, "t1", ConversationKind::Thread, "Thread one"),
            conversation(&discord, "t2", ConversationKind::Thread, "Thread two"),
        ];
        let _ = clamp_nav(&mut app);
        let _ = app.drain_requests();
        let panes = crate::ui::panes(app.width, app.height);
        let inner = crate::ui::inner(panes.conversations);
        // The second visible row is Thread two.
        app.update(
            Msg::Mouse(crossterm::event::MouseEvent {
                kind: crossterm::event::MouseEventKind::Down(
                    crossterm::event::MouseButton::Left,
                ),
                column: inner.x + 2,
                row: inner.y + 1,
                modifiers: KeyModifiers::NONE,
            }),
            now,
        );
        let opened = app.open.as_ref().expect("a conversation opened");
        assert_eq!(opened.key.id, "t2");
        let asks = app.drain_requests();
        assert!(asks.iter().any(|ask| matches!(
            &ask.request,
            Request::Messages { conversation, page: protocol::Page::Newest, .. }
                if conversation.id == "t2"
        )));
        assert!(asks.iter().all(|ask| !matches!(
            ask.request,
            Request::Send { .. }
                | Request::Delete { .. }
                | Request::Discard { .. }
                | Request::StartDirect { .. }
        )));
    }

}
