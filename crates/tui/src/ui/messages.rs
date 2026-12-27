//! The open conversation: day separators, sender groups, times, rich bodies, inline images and
//! file rows, scrolling and paging back. Phase 2 task C adds reactions and the thread pane;
//! task B owns the composer below it.

use crate::app::{App, OpenConversation};
use crate::media;
use crate::text;
use crate::time;
use protocol::{AccountKey, MediaFile, Message, MessageKind, ReplyTo, SendState, ThreadSummary};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Widget};
use ratatui::Frame;

/// Consecutive messages from one sender within this many seconds share a name line.
pub const GROUP_GAP_SECONDS: i64 = 5 * 60;

/// An image box placed in the laid-out conversation.
#[derive(Debug, Clone)]
pub struct MediaBox {
    /// The first laid-out line of the box.
    pub top: usize,
    pub cols: u16,
    pub rows: u16,
    pub file: MediaFile,
    /// The labelled file row shown in the box's first row; reused when the box is partly
    /// scrolled off the top and the image itself cannot draw those rows.
    pub label: Line<'static>,
    /// Longest side in device pixels asked of `Fetch`.
    pub size: u32,
    pub animated_gif: bool,
}

/// The wrapped lines of a conversation and, for each line, which message it came from. The
/// index matters for knowing which messages are on screen (MarkRead) and for anchoring pages.
/// Day separators and blank lines between groups carry `None`, so they never mark a message read.
#[derive(Debug, Default)]
pub struct MessageLayout {
    pub lines: Vec<Line<'static>>,
    pub line_messages: Vec<Option<usize>>,
    /// Custom emoji images sitting on each line, with their column offset.
    pub line_emojis: Vec<Vec<text::EmojiSlot>>,
    /// Every custom emoji named on each line, ready or still on its `:name:` fallback.
    pub line_emoji_files: Vec<Vec<MediaFile>>,
    /// Image boxes for visual attachments.
    pub boxes: Vec<MediaBox>,
    /// Clickable reaction chips on each line, in display columns.
    pub line_reactions: Vec<Vec<crate::ui::picker::ReactionChip>>,
    /// The line is a clickable "↪ N replies in thread" row.
    pub line_thread: Vec<bool>,
    /// Link runs on each line, in display columns, for mouse clicks.
    pub line_links: Vec<Vec<text::LineLink>>,
    /// The attachment index on each line of an attachment's file row or image box.
    pub line_attachments: Vec<Option<usize>>,
}

/// What `layout_with` needs besides the messages and width.
#[derive(Default)]
pub struct LayoutOptions<'a> {
    pub show_spoilers: bool,
    pub media: Option<&'a media::MediaState>,
    pub account: Option<AccountKey>,
}

impl LayoutOptions<'_> {
    fn font(&self) -> ratatui_image::FontSize {
        self.media.map_or(media::DEFAULT_FONT, media::MediaState::font)
    }

    fn emoji_ready(&self, file: &MediaFile) -> bool {
        match (self.media, self.account.as_ref()) {
            (Some(media), Some(account)) => media.ready(account, file),
            _ => false,
        }
    }
}

fn sender_continues(before: &Message, message: &Message) -> bool {
    if before.outgoing != message.outgoing {
        return false;
    }
    if !before.sender.id.is_empty() || !message.sender.id.is_empty() {
        return before.sender.id == message.sender.id;
    }
    before.shown_sender() == message.shown_sender()
}

fn continues(before: &Message, message: &Message) -> bool {
    before.kind == MessageKind::Normal
        && message.kind == MessageKind::Normal
        && sender_continues(before, message)
        && (0..=GROUP_GAP_SECONDS).contains(&(message.sent - before.sent))
}

fn state_words(message: &Message) -> String {
    let mut words = String::new();
    if message.edited {
        words.push_str(" (edited)");
    }
    match &message.state {
        SendState::Sent => {}
        SendState::Pending => words.push_str(" (sending)"),
        SendState::Failed { reason } => words.push_str(&format!(" (failed: {reason})")),
    }
    words
}

fn name_line(message: &Message) -> Line<'static> {
    let style = if message.outgoing {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    };
    let mut spans = vec![Span::styled(
        message.shown_sender().to_owned(),
        style,
    )];
    let state = state_words(message);
    if !state.is_empty() {
        spans.push(Span::styled(state, style));
    }
    spans.push(Span::raw("  "));
    spans.push(Span::styled(
        time::clock(message.sent),
        Style::default().fg(Color::DarkGray),
    ));
    Line::from(spans)
}

fn continuation_time_line(message: &Message) -> Line<'static> {
    Line::from(Span::styled(
        format!("  {}{}", time::clock(message.sent), state_words(message)),
        Style::default().fg(Color::DarkGray),
    ))
}

fn quote_line(reply: &ReplyTo, width: usize) -> Line<'static> {
    let snippet = reply.snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    let words = if reply.story {
        "↳ reply to a story".to_owned()
    } else if reply.deleted {
        format!("↳ {}: (deleted message)", reply.sender)
    } else {
        format!("↳ {}: {snippet}", reply.sender)
    };
    Line::from(Span::styled(
        text::truncate(&words, width),
        Style::default().fg(Color::DarkGray),
    ))
}

fn thread_line(thread: &ThreadSummary, width: usize) -> Line<'static> {
    let noun = if thread.replies == 1 { "reply" } else { "replies" };
    Line::from(Span::styled(
        text::truncate(&format!("↪ {} {noun} in thread", thread.replies), width),
        Style::default().fg(Color::Blue),
    ))
}

fn push_line(
    out: &mut MessageLayout,
    line: Line<'static>,
    emojis: Vec<text::EmojiSlot>,
    emoji_files: Vec<MediaFile>,
    links: Vec<text::LineLink>,
    message: Option<usize>,
) {
    out.lines.push(line);
    out.line_messages.push(message);
    out.line_emojis.push(emojis);
    out.line_emoji_files.push(emoji_files);
    out.line_reactions.push(Vec::new());
    out.line_thread.push(false);
    out.line_links.push(links);
    out.line_attachments.push(None);
}

fn push_blank(out: &mut MessageLayout) {
    push_line(out, Line::default(), Vec::new(), Vec::new(), Vec::new(), None);
}

/// Lays out the messages of one conversation at `width` columns, oldest first, using `now` for
/// the local day labels. This is the plain form for callers with no media state.
#[allow(dead_code)]
pub fn layout(messages: &[Message], width: usize, now: i64) -> MessageLayout {
    layout_with(messages, width, now, &LayoutOptions::default())
}

/// Lays out the messages with the app's media readiness, terminal cell size and spoiler state.
pub fn layout_with(
    messages: &[Message],
    width: usize,
    now: i64,
    opts: &LayoutOptions<'_>,
) -> MessageLayout {
    layout_with_root(None, messages, width, now, opts)
}

/// Lays out a thread pane's root message followed by its replies, without repeating the root
/// if a network's reply page includes it again.
pub fn layout_with_root(
    root: Option<&Message>,
    messages: &[Message],
    width: usize,
    now: i64,
    opts: &LayoutOptions<'_>,
) -> MessageLayout {
    let mut out = MessageLayout::default();
    if width == 0 {
        return out;
    }
    let in_thread = root.is_some();
    let mut all: Vec<&Message> = Vec::with_capacity(messages.len() + usize::from(in_thread));
    if let Some(root) = root {
        all.push(root);
        all.extend(messages.iter().filter(|message| message.id != root.id));
    } else {
        all.extend(messages.iter());
    }
    let emoji_ready = |file: &MediaFile| opts.emoji_ready(file);
    let attachment_media = opts.media.zip(opts.account.as_ref());
    let font = opts.font();
    let mut last_day: Option<(i32, i32)> = None;
    let mut previous: Option<&Message> = None;
    for (index, message) in all.iter().copied().enumerate() {
        let day = time::local_day(message.sent);
        let day_key = (day.year, day.of_year);
        let new_day = last_day != Some(day_key);
        if new_day {
            if last_day.is_some() {
                push_blank(&mut out);
            }
            let label = time::day_label(now, message.sent);
            let words = format!("── {label} ──");
            push_line(
                &mut out,
                Line::from(Span::styled(
                    text::truncate(&words, width),
                    Style::default().fg(Color::DarkGray),
                )),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                None,
            );
            last_day = Some(day_key);
        }
        if message.kind == MessageKind::System {
            if !new_day && !out.lines.is_empty() {
                push_blank(&mut out);
            }
            push_line(
                &mut out,
                continuation_time_line(message),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Some(index),
            );
            let system_style = Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC);
            for body in text::rich_lines(message, width, now, opts.show_spoilers, &emoji_ready) {
                let spans: Vec<Span<'static>> = body
                    .line
                    .spans
                    .into_iter()
                    .map(|span| Span::styled(span.content.into_owned(), system_style))
                    .collect();
                push_line(&mut out, Line::from(spans), Vec::new(), Vec::new(), body.links, Some(index));
            }
            previous = Some(message);
            continue;
        }
        let new_group = new_day || previous.is_none_or(|before| !continues(before, message));
        if new_group {
            if !new_day && !out.lines.is_empty() {
                push_blank(&mut out);
            }
            push_line(&mut out, name_line(message), Vec::new(), Vec::new(), Vec::new(), Some(index));
        } else {
            push_line(
                &mut out,
                continuation_time_line(message),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Some(index),
            );
        }

        if let Some(reply) = message.reply_to.as_ref().filter(|_| !message.deleted) {
            push_line(&mut out, quote_line(reply, width), Vec::new(), Vec::new(), Vec::new(), Some(index));
        }

        let body = text::rich_lines(message, width, now, opts.show_spoilers, &emoji_ready);
        for line in body {
            push_line(&mut out, line.line, line.emojis, line.emoji_files, line.links, Some(index));
        }
        if !message.deleted {
            for (attachment_index, attachment) in message.attachments.iter().enumerate() {
                let rows = media::attachment_rows(
                    attachment,
                    width,
                    font,
                    opts.show_spoilers,
                    attachment_media,
                );
                if let Some(plan) = rows.image {
                    let label = rows.lines.first().cloned().unwrap_or_default();
                    out.boxes.push(MediaBox {
                        top: out.lines.len(),
                        cols: plan.cols,
                        rows: plan.rows,
                        file: plan.file,
                        label,
                        size: plan.fetch_size,
                        animated_gif: plan.animated_gif,
                    });
                }
                let before = out.lines.len();
                for line in rows.lines {
                    push_line(&mut out, line, Vec::new(), Vec::new(), Vec::new(), Some(index));
                }
                for slot in &mut out.line_attachments[before..] {
                    *slot = Some(attachment_index);
                }
            }
        }
        if let Some((line, chips)) =
            crate::ui::picker::reaction_line_with_chips(&message.reactions, width)
        {
            push_line(&mut out, line, Vec::new(), Vec::new(), Vec::new(), Some(index));
            if let Some(last) = out.line_reactions.last_mut() {
                *last = chips;
            }
        }
        if let Some(thread) = message
            .thread
            .as_ref()
            .filter(|thread| thread.replies > 0 && !in_thread)
        {
            push_line(&mut out, thread_line(thread, width), Vec::new(), Vec::new(), Vec::new(), Some(index));
            if let Some(last) = out.line_thread.last_mut() {
                *last = true;
            }
        }
        previous = Some(message);
    }
    out
}

/// Lays out an open conversation or thread pane, including a thread's root message above
/// its replies.
pub fn layout_pane_with(
    pane: &OpenConversation,
    width: usize,
    now: i64,
    opts: &LayoutOptions<'_>,
) -> MessageLayout {
    layout_with_root(pane.root.as_ref(), &pane.messages, width, now, opts)
}

/// The messages a pane draws, oldest first: its root (for a thread) then its replies, with a
/// repeated root dropped.
pub fn display_messages(pane: &OpenConversation) -> Vec<&Message> {
    let mut out = Vec::new();
    if let Some(root) = &pane.root {
        out.push(root);
        out.extend(pane.messages.iter().filter(|message| message.id != root.id));
    } else {
        out.extend(pane.messages.iter());
    }
    out
}

/// The newest sent message on screen in a pane, or the newest drawn message for `visible_newest`.
pub fn visible_newest_pane_with<'a>(
    pane: &'a OpenConversation,
    width: usize,
    height: usize,
    offset_from_bottom: usize,
    now: i64,
    opts: &LayoutOptions<'_>,
) -> Option<&'a Message> {
    if width == 0 || height == 0 {
        return None;
    }
    let messages = display_messages(pane);
    if messages.is_empty() {
        return None;
    }
    let laid = layout_with_root(pane.root.as_ref(), &pane.messages, width, now, opts);
    let total = laid.lines.len();
    let offset = offset_from_bottom.min(total.saturating_sub(height));
    let end = total.saturating_sub(offset);
    let start = end.saturating_sub(height);
    let mut newest: Option<usize> = None;
    for index in laid.line_messages[start..end].iter().flatten() {
        let Some(message) = messages.get(*index) else {
            continue;
        };
        if message.state == SendState::Sent
            && !message.deleted
            && newest.is_none_or(|prev| *index > prev)
        {
            newest = Some(*index);
        }
    }
    newest.and_then(|index| messages.get(index).copied())
}

/// A file touched by the viewport: one for each visible image box and each visible custom emoji.
#[derive(Debug, Clone)]
pub struct VisibleFile {
    pub file: MediaFile,
    pub cols: u16,
    pub rows: u16,
    pub size: u32,
    pub animated_gif: bool,
}

/// The files the on-screen lines `start..end` need fetched or decoded.
pub fn visible_wants(
    laid: &MessageLayout,
    start: usize,
    end: usize,
    font: ratatui_image::FontSize,
) -> Vec<VisibleFile> {
    if start >= end {
        return Vec::new();
    }
    let mut out = Vec::new();
    for image in &laid.boxes {
        if image.top < end && image.top + usize::from(image.rows) > start {
            out.push(VisibleFile {
                file: image.file.clone(),
                cols: image.cols,
                rows: image.rows,
                size: image.size,
                animated_gif: image.animated_gif,
            });
        }
    }
    let emoji_size = media::fetch_size(media::EMOJI_COLS, media::EMOJI_ROWS, font);
    let lines = &laid.line_emoji_files;
    let from = start.min(lines.len());
    let to = end.min(lines.len());
    for line in &lines[from..to] {
        for file in line {
            out.push(VisibleFile {
                file: file.clone(),
                cols: media::EMOJI_COLS,
                rows: media::EMOJI_ROWS,
                size: emoji_size,
                animated_gif: false,
            });
        }
    }
    out
}

/// The newest sent message with at least one line inside the viewport, if any.
#[allow(dead_code)]
pub fn visible_newest(
    messages: &[Message],
    width: usize,
    height: usize,
    offset_from_bottom: usize,
    now: i64,
) -> Option<&Message> {
    visible_newest_with(messages, width, height, offset_from_bottom, now, &LayoutOptions::default())
}

/// Like [`visible_newest`], with the app's media-aware layout options.
pub fn visible_newest_with<'a>(
    messages: &'a [Message],
    width: usize,
    height: usize,
    offset_from_bottom: usize,
    now: i64,
    opts: &LayoutOptions<'_>,
) -> Option<&'a Message> {
    if width == 0 || height == 0 || messages.is_empty() {
        return None;
    }
    let laid = layout_with(messages, width, now, opts);
    let total = laid.lines.len();
    let offset = offset_from_bottom.min(total.saturating_sub(height));
    let end = total.saturating_sub(offset);
    let start = end.saturating_sub(height);
    let mut newest: Option<usize> = None;
    for index in laid.line_messages[start..end].iter().flatten() {
        if messages[*index].state == SendState::Sent
            && !messages[*index].deleted
            && newest.is_none_or(|prev| *index > prev)
        {
            newest = Some(*index);
        }
    }
    newest.map(|index| &messages[index])
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

fn layout_for_pane(app: &App, pane: &OpenConversation, width: usize) -> MessageLayout {
    let opts = LayoutOptions {
        show_spoilers: app.show_spoilers,
        media: Some(&app.media),
        account: Some(pane.key.account()),
    };
    layout_pane_with(pane, width, unix_now(), &opts)
}

/// The half-open line range `[start, end)` on screen, the same for drawing, MarkRead and clicks.
fn viewport_bounds(
    total: usize,
    height: usize,
    offset_from_bottom: usize,
) -> (usize, usize) {
    let offset = offset_from_bottom.min(total.saturating_sub(height));
    let end = total.saturating_sub(offset);
    let start = end.saturating_sub(height);
    (start, end)
}

/// What a click at a screen cell inside the message pane hits.
#[derive(Debug, Clone, PartialEq)]
pub enum MessageClick {
    /// Select this message.
    Select(String),
    /// Reveal spoilers by clicking a covered spoiler.
    Spoiler,
    /// Toggle this reaction on the message that owns the clicked chip.
    Reaction {
        message_id: String,
        reaction: protocol::Reaction,
    },
    /// Open the thread whose reply line was clicked.
    Thread(String),
    /// Open a clicked link or file row/image.
    Open {
        message_id: String,
        item: crate::open::OpenItem,
    },
    /// A clicked link or file refused by the open guards, with words to show.
    Refused {
        message_id: String,
        words: String,
    },
}

fn rect_has(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x + rect.width
        && row >= rect.y
        && row < rect.y + rect.height
}

/// Hit-tests a message pane point using the same layout, viewport range and media state the
/// drawing uses.
pub fn click_target(app: &App, area: Rect, col: u16, row: u16) -> Option<MessageClick> {
    let pane = app.open.as_ref()?;
    click_target_pane(app, pane, area, col, row)
}

/// Hit-tests a message pane (a conversation or a thread) with the same layout the drawing
/// uses.
pub fn click_target_pane(
    app: &App,
    pane: &OpenConversation,
    area: Rect,
    col: u16,
    row: u16,
) -> Option<MessageClick> {
    let inner = crate::ui::inner(area);
    if !rect_has(inner, col, row) {
        return None;
    }
    if (!pane.loaded && pane.root.is_none()) || pane.messages.is_empty() && pane.root.is_none() {
        return None;
    }
    let laid = layout_for_pane(app, pane, usize::from(inner.width));
    let (start, end) = viewport_bounds(
        laid.lines.len(),
        usize::from(inner.height),
        pane.offset_from_bottom,
    );
    let line_index = start + usize::from(row - inner.y);
    if line_index >= end {
        return None;
    }
    let col_index = usize::from(col - inner.x);
    let line = laid.lines.get(line_index)?;
    if text::hidden_spoiler_at(line, col_index) {
        return Some(MessageClick::Spoiler);
    }
    let messages = display_messages(pane);
    let message_index = laid.line_messages.get(line_index).copied().flatten()?;
    let message = messages.get(message_index)?;
    if let Some(chips) = laid.line_reactions.get(line_index) {
        for chip in chips {
            if col_index >= chip.start && col_index < chip.end {
                return Some(MessageClick::Reaction {
                    message_id: message.id.clone(),
                    reaction: chip.reaction.clone(),
                });
            }
        }
    }
    if message.deleted || message.call.is_some() {
        return None;
    }
    if laid.line_thread.get(line_index).copied().unwrap_or(false) {
        return Some(MessageClick::Thread(message.id.clone()));
    }
    if let Some(link) = laid
        .line_links
        .get(line_index)
        .and_then(|links| links.iter().find(|link| col_index >= link.start && col_index < link.end))
    {
        return Some(match crate::open::span_link_item(&link.url, &link.label) {
            Ok(item) => MessageClick::Open {
                message_id: message.id.clone(),
                item: crate::open::OpenItem::Link(item),
            },
            Err(words) => MessageClick::Refused {
                message_id: message.id.clone(),
                words,
            },
        });
    }
    if message.kind == MessageKind::System {
        return None;
    }
    if let Some(attachment_index) = laid.line_attachments.get(line_index).copied().flatten() {
        let Some(attachment) = message.attachments.get(attachment_index) else {
            return Some(MessageClick::Select(message.id.clone()));
        };
        if attachment.spoiler && !app.show_spoilers {
            return Some(MessageClick::Select(message.id.clone()));
        }
        if crate::open::out_of_scope(attachment) {
            return Some(MessageClick::Refused {
                message_id: message.id.clone(),
                words: "Audio and video are not opened here.".to_owned(),
            });
        }
        let item = crate::open::OpenItem::File(crate::open::file_target(
            &pane.key.account(),
            attachment,
        ));
        return Some(MessageClick::Open {
            message_id: message.id.clone(),
            item,
        });
    }
    Some(MessageClick::Select(message.id.clone()))
}

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let title = app
        .open
        .as_ref()
        .map_or_else(|| "Messages".to_owned(), |pane| crate::ui::sidebar::titled(&pane.row));
    draw_pane(frame, app, area, app.open.as_ref(), &title);
}

pub fn draw_thread(frame: &mut Frame, app: &App, area: Rect) {
    let Some(thread) = app.thread.as_ref() else {
        return;
    };
    let title = text::truncate(
        &format!("Thread · {}", crate::ui::sidebar::titled(&thread.pane.row)),
        usize::from(area.width.saturating_sub(4)).max(1),
    );
    draw_pane(frame, app, area, Some(&thread.pane), &title);
}

fn draw_pane(
    frame: &mut Frame,
    app: &App,
    area: Rect,
    pane: Option<&OpenConversation>,
    title: &str,
) {
    let title = text::truncate(title, usize::from(area.width.saturating_sub(4)).max(1));
    let block = Block::bordered().title(format!(" {title} "));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let Some(pane) = pane else {
        frame.render_widget(
            Paragraph::new("Select a conversation on the left.")
                .style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    };
    if !pane.loaded && pane.root.is_none() {
        frame.render_widget(
            Paragraph::new("Loading messages…").style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }
    if pane.messages.is_empty() && pane.root.is_none() {
        frame.render_widget(
            Paragraph::new("No messages.").style(Style::default().fg(Color::DarkGray)),
            inner,
        );
        return;
    }
    let account = pane.key.account();
    let laid = layout_for_pane(app, pane, usize::from(inner.width));
    let total = laid.lines.len();
    let height = usize::from(inner.height);
    let (start, end) = viewport_bounds(total, height, pane.offset_from_bottom);
    let messages = display_messages(pane);
    let selected = app
        .picker
        .selected_message_id(&pane.key)
        .and_then(|id| messages.iter().position(|message| message.id == id));
    for (row, line) in laid.lines[start..end].iter().enumerate() {
        let y = inner.y + row as u16;
        let mut line = line.clone();
        if let Some(index) = selected {
            if laid.line_messages.get(start + row).copied().flatten() == Some(index) {
                line = line.style(Style::default().bg(Color::DarkGray));
            }
        }
        frame.render_widget(
            Paragraph::new(line),
            Rect::new(inner.x, y, inner.width, 1),
        );
    }
    {
        let buf = frame.buffer_mut();
        let view_rows = (end - start) as i64;
        for (row, y) in (inner.y..inner.y + (end - start) as u16).enumerate() {
            let line_index = start + row;
            if let Some(slots) = laid.line_emojis.get(line_index) {
                for slot in slots {
                    if let Some(prepared) = app.media.get(
                        &account,
                        &slot.file.id,
                        media::EMOJI_COLS,
                        media::EMOJI_ROWS,
                    ) {
                        let x = inner.x + slot.col as u16;
                        if x.saturating_add(media::EMOJI_COLS) <= inner.right() {
                            prepared.draw_full(
                                Rect::new(x, y, media::EMOJI_COLS, media::EMOJI_ROWS),
                                buf,
                            );
                        }
                    }
                }
            }
        }
        for image in &laid.boxes {
            let top = image.top as i64 - start as i64;
            let bottom = top + i64::from(image.rows);
            if top >= view_rows || bottom <= 0 {
                continue;
            }
            let drawn = match app
                .media
                .get(&account, &image.file.id, image.cols, image.rows)
            {
                Some(prepared) if top >= 0 && bottom <= view_rows => {
                    let cols = image.cols.min(inner.width);
                    if cols > 0 && image.rows > 0 {
                        prepared.draw_full(
                            Rect::new(inner.x, inner.y + top as u16, cols, image.rows),
                            buf,
                        );
                    }
                    true
                }
                Some(prepared) => prepared.draw_sliced(inner, 0, top as i16, buf),
                None => false,
            };
            if !drawn && top < 0 {
                // The box's own labelled first row scrolled off the top. Without a sliced
                // image draw its label on the first visible row so the reserved rows are
                // never unexplained blank space.
                Paragraph::new(image.label.clone()).render(
                    Rect::new(inner.x, inner.y, inner.width, 1),
                    buf,
                );
            }
        }
    }
    if pane.older && !pane.loading_older && start == 0 {
        // A quiet hint that scrolling up loads what came before.
        let width = usize::from(inner.width);
        if width > 0 {
            frame.render_widget(
                Paragraph::new(text::truncate("↑ older messages", width))
                    .style(Style::default().fg(Color::DarkGray)),
                Rect::new(inner.x, inner.y, inner.width, 1),
            );
        }
    }
    if pane.root.is_some() && !pane.loaded {
        let width = usize::from(inner.width);
        if width > 0 && inner.height > 0 {
            frame.render_widget(
                Paragraph::new(text::truncate("Loading replies…", width))
                    .style(Style::default().fg(Color::DarkGray)),
                Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
            );
        }
    }
}

/// Lines of one conversation at the current pane width, for the app's scroll bounds.
#[allow(dead_code)]
pub fn line_count(pane: &OpenConversation, width: usize, now: i64) -> usize {
    layout(&pane.messages, width, now).lines.len()
}

/// Like [`line_count`], with the app's media-aware layout options.
pub fn line_count_with(
    pane: &OpenConversation,
    width: usize,
    now: i64,
    opts: &LayoutOptions<'_>,
) -> usize {
    layout_pane_with(pane, width, now, opts).lines.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{Attachment, ConversationKind, Key, MediaKind, Network, Style as SpanStyle};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn day_layout(messages: &[Message], width: usize, now: i64) -> Vec<String> {
        layout(messages, width, now)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn replies_quote_what_they_answer_and_thread_roots_count_their_replies() {
        let t = 1_700_000_000;
        let mut answer = Message::plain("2", "Bob", "yes", t, false);
        answer.reply_to = Some(protocol::ReplyTo {
            id: "1".into(),
            sender: "Ada".into(),
            snippet: "lunch\ntoday?".into(),
            person: None,
            deleted: false,
            thumb: None,
            story: false,
        });
        answer.thread = Some(protocol::ThreadSummary {
            id: "t".into(),
            replies: 2,
            last: 0,
            participants: Vec::new(),
            unread: 0,
        });
        let rendered = day_layout(&[answer], 40, t);
        assert_eq!(&rendered[2..], &["↳ Ada: lunch today?", "yes", "↪ 2 replies in thread"]);
    }

    #[test]
    fn layout_has_a_day_separator_name_time_and_wrapped_body() {
        let sent = 1_700_000_000;
        let messages = vec![Message::plain("1", "Ada", "one two three four", sent, false)];
        let laid = layout(&messages, 8, sent);
        let rendered: Vec<String> = laid.lines.iter().map(ToString::to_string).collect();
        assert_eq!(rendered[0], text::truncate("── Today ──", 8));
        assert!(rendered[1].starts_with("Ada  "), "{:?}", rendered[1]);
        assert!(rendered[1].contains(&time::clock(sent)), "{:?}", rendered[1]);
        assert_eq!(&rendered[2..], &["one two", "three", "four"]);
        assert_eq!(laid.line_messages[0], None);
        assert!(laid.line_messages[1..].iter().all(|index| *index == Some(0)));
    }

    #[test]
    fn consecutive_messages_from_one_sender_share_a_name_line_and_each_shows_its_time() {
        let t = 1_700_000_000;
        let mut first = Message::plain("1", "Ada", "hello", t, false);
        first.sender.id = "ada".into();
        let mut second = Message::plain("2", "Ada", "again", t + 60, false);
        second.sender.id = "ada".into();
        let mut third = Message::plain("3", "Bob", "hi", t + 61, false);
        third.sender.id = "bob".into();
        let messages = vec![first, second, third];
        let rendered = day_layout(&messages, 40, t);
        // Divider, Ada name + time, body, continuation time, body, blank, Bob name + time, body.
        assert_eq!(rendered[0], "── Today ──");
        assert_eq!(rendered[1], format!("Ada  {}", time::clock(t)));
        assert_eq!(rendered[2], "hello");
        assert_eq!(rendered[3], format!("  {}", time::clock(t + 60)));
        assert_eq!(rendered[4], "again");
        assert_eq!(rendered[5], "");
        assert_eq!(rendered[6], format!("Bob  {}", time::clock(t + 61)));
        assert_eq!(rendered[7], "hi");
        assert_eq!(rendered.iter().filter(|line| line.starts_with("Ada")).count(), 1);
    }

    #[test]
    fn a_different_sender_id_splits_the_group_even_with_the_same_display_name() {
        let t = 1_700_000_000;
        let mut first = Message::plain("1", "Ada", "one", t, false);
        first.sender.id = "1".into();
        let mut second = Message::plain("2", "Ada", "two", t + 1, false);
        second.sender.id = "2".into();
        let rendered = day_layout(&[first, second], 40, t);
        assert_eq!(rendered[0], "── Today ──");
        assert_eq!(rendered[1], format!("Ada  {}", time::clock(t)));
        assert_eq!(rendered[2], "one");
        assert_eq!(rendered[3], "");
        assert_eq!(rendered[4], format!("Ada  {}", time::clock(t + 1)));
        assert_eq!(rendered[5], "two");
    }

    #[test]
    fn an_empty_sender_id_falls_back_to_the_display_name() {
        let t = 1_700_000_000;
        let first = Message::plain("1", "Ada", "one", t, false);
        let second = Message::plain("2", "Ada", "two", t + 1, false);
        let rendered = day_layout(&[first, second], 40, t);
        assert_eq!(rendered[1], format!("Ada  {}", time::clock(t)));
        assert_eq!(rendered[2], "one");
        assert!(rendered[3].starts_with("  "));
        assert_eq!(rendered[4], "two");
    }

    #[test]
    fn a_long_gap_starts_a_new_group_at_the_named_boundary() {
        let t = 1_700_000_000;
        let mut first = Message::plain("1", "Ada", "one", t, false);
        first.sender.id = "ada".into();
        let mut same = Message::plain("2", "Ada", "two", t + GROUP_GAP_SECONDS, false);
        same.sender.id = "ada".into();
        let rendered = day_layout(&[first, same], 40, t);
        assert!(rendered[3].starts_with("  "), "{rendered:?}");

        let mut before = Message::plain("1", "Ada", "one", t, false);
        before.sender.id = "ada".into();
        let mut after = Message::plain("2", "Ada", "two", t + GROUP_GAP_SECONDS + 1, false);
        after.sender.id = "ada".into();
        let rendered = day_layout(&[before, after], 40, t);
        assert_eq!(rendered[3], "");
        assert_eq!(rendered[4], format!("Ada  {}", time::clock(t + GROUP_GAP_SECONDS + 1)));
    }

    #[test]
    fn a_day_change_adds_a_separator_and_starts_a_new_group() {
        let t = 1_700_000_000;
        let next = t + 86_400;
        let mut first = Message::plain("1", "Ada", "old", t, false);
        first.sender.id = "ada".into();
        let mut second = Message::plain("2", "Ada", "new", next, false);
        second.sender.id = "ada".into();
        let rendered = day_layout(&[first, second], 40, next);
        assert_eq!(rendered[0], "── Yesterday ──");
        assert_eq!(rendered[1], format!("Ada  {}", time::clock(t)));
        assert_eq!(rendered[2], "old");
        assert_eq!(rendered[3], "");
        assert_eq!(rendered[4], "── Today ──");
        assert_eq!(rendered[5], format!("Ada  {}", time::clock(next)));
        assert_eq!(rendered[6], "new");
    }

    #[test]
    fn visible_newest_skips_failed_and_messages_below_the_fold() {
        let now = 1_700_000_000;
        let first = Message::plain("1", "Ada", "old", now, false);
        let mut second = Message::plain("2", "Ada", "new", now + 60, false);
        second.state = SendState::Failed {
            reason: "webhook".into(),
        };
        // Divider, Ada name, old, continuation time, new -> height 2 shows time and new.
        let messages = vec![first.clone(), second];
        let newest = visible_newest(&messages, 40, 2, 1, now).unwrap();
        assert_eq!(newest.id, "1");

        let mut first = first;
        first.state = SendState::Pending;
        let messages = vec![first];
        assert!(visible_newest(&messages, 40, 2, 0, now).is_none());
    }

    #[test]
    fn visible_newest_counts_separators_names_and_blank_lines() {
        let t = 1_700_000_000;
        let mut first = Message::plain("1", "Ada", "old", t, false);
        first.sender.id = "ada".into();
        let mut second = Message::plain("2", "Bob", "new", t + 60, false);
        second.sender.id = "bob".into();
        let messages = vec![first, second];
        // 0 divider, 1 Ada name, 2 old, 3 blank, 4 Bob name, 5 new.
        let laid = layout(&messages, 40, t);
        assert_eq!(laid.lines.len(), 6);
        assert_eq!(laid.line_messages, vec![None, Some(0), Some(0), None, Some(1), Some(1)]);

        // A one-line window on the blank separator shows no message.
        assert!(visible_newest(&messages, 40, 1, 2, t).is_none());
        // A window on Ada's body returns Ada, not Bob.
        assert_eq!(visible_newest(&messages, 40, 1, 3, t).unwrap().id, "1");
        // A window on Bob's name line belongs to Bob.
        assert_eq!(visible_newest(&messages, 40, 1, 1, t).unwrap().id, "2");
        // A window on the day separator alone shows nothing.
        assert!(visible_newest(&messages, 40, 1, 5, t).is_none());
    }

    #[test]
    fn offset_moves_the_viewport_up_with_group_lines_included() {
        let t = 1_700_000_000;
        let mut messages: Vec<Message> = (0..4)
            .map(|n| {
                let mut m = Message::plain(n.to_string(), "Ada", format!("line {n}"), t + n * 10, false);
                m.sender.id = "ada".into();
                m
            })
            .collect();
        // Divider, name, 4 bodies, 3 continuation times = 9 lines.
        let total = layout(&messages, 40, t).lines.len();
        assert_eq!(total, 9);
        assert_eq!(visible_newest(&messages, 40, 4, 0, t).unwrap().id, "3");
        assert_eq!(visible_newest(&messages, 40, 4, 5, t).unwrap().id, "1");
        messages[1].state = SendState::Failed {
            reason: "webhook".into(),
        };
        assert_eq!(visible_newest(&messages, 40, 4, 5, t).unwrap().id, "0");
    }

    #[test]
    fn line_count_matches_layout_including_separators_names_and_blanks() {
        let t = 1_700_000_000;
        let row = protocol::Conversation::new(
            Key::new(
                &protocol::AccountKey {
                    network: Network::Discord,
                    account: "1".into(),
                },
                "c1",
            ),
            ConversationKind::Direct,
            "Ada",
        );
        let mut first = Message::plain("1", "Ada", "one", t, false);
        first.sender.id = "ada".into();
        let mut second = Message::plain("2", "Bob", "two", t + 86_400, false);
        second.sender.id = "bob".into();
        let pane = OpenConversation {
            key: row.key.clone(),
            row,
            root: None,
            messages: vec![first, second],
            last_read: None,
            older: false,
            newer: false,
            loaded: true,
            loading_newest: false,
            refresh_newest: false,
            loading_older: false,
            offset_from_bottom: 0,
            typists: Vec::new(),
        };
        // Divider, name, body, blank, divider, name, body.
        assert_eq!(line_count(&pane, 40, t + 86_400), 7);
    }

    fn test_app_with(messages: Vec<Message>) -> App {
        let account = protocol::AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let row = protocol::Conversation::new(
            Key::new(&account, "c1"),
            ConversationKind::Direct,
            "Ada",
        );
        let mut app = App::new(100, 30);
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
        app
    }

    fn screen(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, app, frame.area())).unwrap();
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
    fn styled_message_renders_in_the_pane_and_hidden_spoilers_stay_covered() {
        let text = "plain secret";
        let start = text.find("secret").unwrap();
        let mut message = Message::plain("m1", "Ada", text, 1_700_000_000, false);
        message.spans = vec![protocol::Span {
            start: start as u32,
            end: (start + 6) as u32,
            style: SpanStyle::Spoiler,
        }];
        let mut app = test_app_with(vec![message]);
        let hidden = screen(&app);
        assert!(hidden.contains("plain"), "{hidden}");
        assert!(!hidden.contains("secret"), "{hidden}");
        assert!(hidden.contains("██████"), "{hidden}");
        app.show_spoilers = true;
        let shown = screen(&app);
        assert!(shown.contains("secret"), "{shown}");
    }

    #[test]
    fn rich_spans_render_with_their_styles_in_the_pane() {
        let text = "bold code";
        let mut message = Message::plain("m1", "Ada", text, 1_700_000_000, false);
        message.spans = vec![
            protocol::Span {
                start: 0,
                end: 4,
                style: SpanStyle::Bold,
            },
            protocol::Span {
                start: 5,
                end: 9,
                style: SpanStyle::Code,
            },
        ];
        let app = test_app_with(vec![message]);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| draw(frame, &app, frame.area())).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let rows: Vec<String> = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect();
        let y = rows
            .iter()
            .position(|row| row.contains("bold") && row.contains("code"))
            .unwrap_or_else(|| panic!("body row in {rows:?}"));
        let x = rows[y].find("bold").unwrap();
        let cell = buffer
            .cell((x as u16, y as u16))
            .expect("body cell");
        assert!(cell.modifier.contains(Modifier::BOLD));
        let code_x = rows[y].find("code").unwrap();
        let code_cell = buffer
            .cell((code_x as u16, y as u16))
            .expect("code cell");
        assert!(!code_cell.modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn an_image_attachment_lays_out_a_box_and_file_rows_render() {
        let mut file = MediaFile::new("p1", MediaKind::Image);
        file.width = 800;
        file.height = 600;
        file.path = Some("/tmp/p1.png".into());
        let photo = Attachment::new("sunset.jpg", file);

        let mut doc = MediaFile::new("f1", MediaKind::File);
        doc.bytes = 1200;
        doc.path = Some("/tmp/notes.pdf".into());
        let mut document = Attachment::new("notes.pdf", doc);
        document.mime = "application/pdf".into();

        let mut message = Message::plain("m1", "Ada", "look", 1_700_000_000, false);
        message.attachments = vec![photo, document];
        let laid = layout(&[message], 32, 1_700_000_000);
        assert_eq!(laid.boxes.len(), 1);
        let image = &laid.boxes[0];
        assert_eq!(image.file.id, "p1");
        assert!(image.cols <= 32);
        assert!(image.rows > 1);
        assert!(laid.lines[image.top].to_string().contains("sunset.jpg"));
        assert!(laid.lines[image.top + usize::from(image.rows)]
            .to_string()
            .contains("notes.pdf"));

        let mut message = Message::plain("m2", "Ada", "look", 1_700_000_000, false);
        let mut photo = Attachment::new(
            "sunset.jpg",
            {
                let mut file = MediaFile::new("p2", MediaKind::Image);
                file.width = 400;
                file.height = 300;
                file
            },
        );
        photo.spoiler = true;
        message.attachments = vec![photo];
        let app = test_app_with(vec![message]);
        let hidden = screen(&app);
        assert!(hidden.contains("Spoiler"), "{hidden}");
        assert!(!hidden.contains("sunset.jpg"), "{hidden}");
    }

    #[test]
    fn visible_wants_only_includes_boxes_on_screen() {
        let mut file = MediaFile::new("p1", MediaKind::Image);
        file.width = 400;
        file.height = 400;
        let attachment = Attachment::new("big.png", file);
        let mut message = Message::plain("m1", "Ada", "top", 1_700_000_000, false);
        message.attachments.push(attachment);
        let laid = layout(&[message], 40, 1_700_000_000);
        assert_eq!(laid.boxes.len(), 1);
        let top = laid.boxes[0].top;
        let rows = usize::from(laid.boxes[0].rows);
        assert!(visible_wants(&laid, top, top + rows, media::DEFAULT_FONT).iter().any(|w| w.file.id == "p1"));
        let before = top.saturating_sub(1);
        if before < top {
            assert!(visible_wants(&laid, 0, before, media::DEFAULT_FONT).is_empty());
        }
    }

    #[test]
    fn custom_emoji_keeps_its_fallback_until_the_image_is_ready() {
        let account = protocol::AccountKey {
            network: Network::Discord,
            account: "1".into(),
        };
        let media_state = media::MediaState::default();
        let mut file = MediaFile::new("e1", MediaKind::Emoji);
        file.path = Some("/tmp/e1.png".into());
        let mut message = Message::plain("m1", "Ada", "hi :wave: there", 1_700_000_000, false);
        let start = message.text.find(":wave:").unwrap();
        message.spans = vec![protocol::Span {
            start: start as u32,
            end: (start + 6) as u32,
            style: SpanStyle::Emoji { file },
        }];
        let opts = LayoutOptions {
            show_spoilers: false,
            media: Some(&media_state),
            account: Some(account),
        };
        let waiting = layout_with(&[message], 40, 1_700_000_000, &opts);
        assert!(waiting.lines.iter().any(|line| line.to_string().contains(":wave:")));
        assert!(waiting.line_emojis.iter().all(Vec::is_empty));
        assert!(waiting.line_emoji_files.iter().flatten().any(|file| file.id == "e1"));
        let wants = visible_wants(&waiting, 0, waiting.lines.len(), media::DEFAULT_FONT);
        assert!(wants.iter().any(|want| want.file.id == "e1" && want.cols == 2 && want.rows == 1));
    }

    #[test]
    fn a_partly_visible_image_without_a_sliced_form_still_shows_a_labelled_placeholder() {
        let mut file = MediaFile::new("p1", MediaKind::Image);
        file.width = 800;
        file.height = 600;
        let attachment = Attachment::new("sunset.jpg", file);
        let mut image_message = Message::plain("m1", "Ada", "look", 1_700_000_000, false);
        image_message.attachments.push(attachment);
        let mut messages = vec![image_message];
        for i in 0..30 {
            messages.push(Message::plain(format!("t{i}"), "Ada", format!("line {i}"), 1_700_000_100 + i, false));
        }
        let mut app = test_app_with(messages);
        let account = app.open.as_ref().unwrap().key.account();
        let opts = LayoutOptions {
            show_spoilers: false,
            media: Some(&app.media),
            account: Some(account.clone()),
        };
        let laid = layout_with(&app.open.as_ref().unwrap().messages, 100, 1_700_000_000, &opts);
        let image = laid.boxes[0].clone();
        assert!(image.rows > 2);
        // The image is ready but has no sliced form (as happens when slicing fails or is
        // unsupported); the box is scrolled two rows above the top of the viewport.
        let prepared = media::Prepared {
            full: media::raw_iterm2_protocol(b"x", image.cols, image.rows),
            sliced: None,
            weight: 10,
        };
        app.media.insert_for_test(
            media::CacheKey {
                account,
                id: "p1".into(),
                cols: image.cols,
                rows: image.rows,
            },
            prepared,
        );
        let height = 28usize;
        let start = image.top + 2;
        let end = (start + height).min(laid.lines.len());
        app.open.as_mut().unwrap().offset_from_bottom = laid.lines.len() - end;
        let drawn = screen(&app);
        let first_pane_row = drawn.lines().nth(1).unwrap_or("");
        assert!(first_pane_row.contains("sunset.jpg"), "{drawn}");
        assert!(first_pane_row.contains('▣'), "{drawn}");
    }

    #[test]
    fn a_partly_visible_unloaded_image_shows_its_label_when_the_top_row_is_scrolled_off() {
        let mut file = MediaFile::new("p1", MediaKind::Image);
        file.width = 800;
        file.height = 600;
        let attachment = Attachment::new("sunset.jpg", file);
        let mut image_message = Message::plain("m1", "Ada", "look", 1_700_000_000, false);
        image_message.attachments.push(attachment);
        let mut messages = vec![image_message];
        for i in 0..30 {
            messages.push(Message::plain(format!("t{i}"), "Ada", format!("line {i}"), 1_700_000_100 + i, false));
        }
        let mut app = test_app_with(messages);
        let opts = LayoutOptions {
            show_spoilers: false,
            media: Some(&app.media),
            account: Some(app.open.as_ref().unwrap().key.account()),
        };
        let laid = layout_with(&app.open.as_ref().unwrap().messages, 100, 1_700_000_000, &opts);
        let image = laid.boxes[0].clone();
        let height = 28usize;
        let start = image.top + 2;
        let end = (start + height).min(laid.lines.len());
        app.open.as_mut().unwrap().offset_from_bottom = laid.lines.len() - end;
        let drawn = screen(&app);
        let first_pane_row = drawn.lines().nth(1).unwrap_or("");
        assert!(first_pane_row.contains("sunset.jpg"), "{drawn}");
    }

}
