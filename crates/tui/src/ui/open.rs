//! The small chooser listing a message's links and files, with their real destinations.
//! Drawing and mouse hit-testing share one geometry, as the picker and palette do.

use crate::app::App;
use crate::open::{Chooser, FileSafety, OpenItem};
use crate::text;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;

const MAX_W: u16 = 72;
const MAX_ROWS_H: u16 = 12;

#[derive(Debug, Clone, Copy)]
pub struct Geometry {
    pub rect: Rect,
    pub inner: Rect,
    pub list: Rect,
}

fn rect_has(rect: Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.x + rect.width
        && row >= rect.y
        && row < rect.y + rect.height
}

/// Shared geometry for drawing and clicks. The list leaves one line for the footer/hint.
pub fn geometry(width: u16, height: u16, item_count: usize) -> Option<Geometry> {
    let body_height = height.saturating_sub(1);
    if width < 8 || body_height < 5 {
        return None;
    }
    let w = width.saturating_sub(4).clamp(8, MAX_W);
    let wanted_rows = item_count.clamp(1, usize::from(MAX_ROWS_H)) as u16;
    let max_h = body_height.saturating_sub(2).max(5);
    let h = (wanted_rows + 3).min(max_h).min(body_height);
    if h < 5 {
        return None;
    }
    let x = (width.saturating_sub(w)) / 2;
    let y = (body_height.saturating_sub(h)) / 2;
    let rect = Rect::new(x, y, w.min(width), h);
    let inner = crate::ui::inner(rect);
    if inner.width == 0 || inner.height < 2 {
        return None;
    }
    let list = Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1));
    Some(Geometry { rect, inner, list })
}

fn visible_start(selected: usize, total: usize, rows: usize) -> usize {
    if total <= rows || rows == 0 {
        0
    } else {
        selected
            .saturating_sub(rows.saturating_sub(1))
            .min(total - rows)
    }
}

/// The item under a screen cell, or `None` when the cell is not on a row.
pub fn item_at(chooser: &Chooser, width: u16, height: u16, col: u16, row: u16) -> Option<usize> {
    let geo = geometry(width, height, chooser.items.len())?;
    if !rect_has(geo.list, col, row) || !rect_has(geo.rect, col, row) {
        return None;
    }
    let rows = usize::from(geo.list.height).max(1);
    let start = visible_start(chooser.selected, chooser.items.len(), rows);
    let offset = usize::from(row - geo.list.y);
    let index = start + offset;
    (index < chooser.items.len()).then_some(index)
}

fn clean(words: &str) -> String {
    words
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn item_words(item: &OpenItem) -> (String, String) {
    match item {
        OpenItem::Link(link) => {
            let label = if link.label.is_empty() || link.label == link.target {
                link.target.clone()
            } else if link.masked {
                format!("{} → {}", link.label, link.target)
            } else {
                format!("{} — {}", link.label, link.target)
            };
            ("Link".to_owned(), clean(&label))
        }
        OpenItem::File(file) => {
            let suffix = match file.safety {
                FileSafety::Safe => String::new(),
                FileSafety::Dangerous => " · not opened: can run code".to_owned(),
                FileSafety::Unknown => " · not opened: unknown type".to_owned(),
            };
            ("File".to_owned(), clean(&format!("{}{suffix}", file.name)))
        }
    }
}

pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let Some(chooser) = app.open_chooser.as_ref() else {
        return;
    };
    let Some(geo) = geometry(area.width, area.height, chooser.items.len()) else {
        return;
    };
    frame.render_widget(Clear, geo.rect);
    let block = Block::bordered()
        .title(Span::styled(
            " Open link or file ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
        .border_style(Style::default().fg(Color::Cyan));
    frame.render_widget(block, geo.rect);
    let width = usize::from(geo.list.width);
    let rows = usize::from(geo.list.height).max(1);
    let start = visible_start(chooser.selected, chooser.items.len(), rows);
    for (offset, (index, item)) in chooser
        .items
        .iter()
        .enumerate()
        .skip(start)
        .take(rows)
        .enumerate()
    {
        let selected = index == chooser.selected;
        let (kind, words) = item_words(item);
        let line = format!(" {kind:4}  {words}");
        let style = if selected {
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        frame.render_widget(
            Paragraph::new(Span::styled(text::truncate(&line, width), style)),
            Rect::new(geo.list.x, geo.list.y + offset as u16, geo.list.width, 1),
        );
    }
    let footer = chooser
        .current()
        .and_then(|item| match item {
            OpenItem::Link(link) => link.warning.as_deref().map(clean),
            OpenItem::File(_) => None,
        })
        .unwrap_or_else(|| "↑↓ move  Enter open  Esc cancel".to_owned());
    frame.render_widget(
        Paragraph::new(Span::styled(
            text::truncate(&footer, width),
            Style::default().fg(Color::Gray),
        )),
        Rect::new(
            geo.inner.x,
            geo.inner.y + geo.inner.height.saturating_sub(1),
            geo.inner.width,
            1,
        ),
    );
}
