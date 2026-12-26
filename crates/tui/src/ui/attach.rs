//! The attach-path prompt: type or complete a path with `~` expansion and Tab completion.

use crate::app::App;
use crate::text;
use crate::ui;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use protocol::Key;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use std::time::Instant;

#[derive(Debug, Default)]
pub struct Prompt {
    pub open: bool,
    pub target: Option<Key>,
    pub as_text: bool,
    pub input: String,
    pub pending: Option<u64>,
    pub completion_id: u64,
    pub completions: Vec<String>,
}

pub fn geometry(width: u16, height: u16, completion_rows: usize) -> Option<(Rect, Rect)> {
    if width < 12 || height < 6 {
        return None;
    }
    let rows = completion_rows.min(8) as u16;
    let w = width.saturating_sub(4).clamp(12, 86);
    let want_h = 4 + rows;
    let h = want_h.min(height.saturating_sub(2)).max(5);
    let x = width.saturating_sub(w) / 2;
    let y = height.saturating_sub(h) / 2;
    let rect = Rect::new(x, y, w, h);
    let inner = ui::inner(rect);
    (inner.width > 0 && inner.height >= 3).then_some((rect, inner))
}

pub fn close(app: &mut App) {
    app.attach_prompt = Prompt::default();
}

/// Handles one key while the attach-path prompt is open. `?` and digits are text here.
pub fn handle_key(app: &mut App, key: KeyEvent, now: Instant) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    if ctrl && key.code == KeyCode::Char('c') {
        app.quit = true;
        return true;
    }
    if ctrl && key.code == KeyCode::Char('k') {
        close(app);
        return crate::ui::search::open(app);
    }
    match key.code {
        KeyCode::Esc => {
            close(app);
            return true;
        }
        KeyCode::Enter if alt || ctrl => {
            return insert_as_text(app, now);
        }
        _ => {}
    }
    if app.attach_prompt.pending.is_some() && key.code != KeyCode::Esc {
        // A check is in flight: allow Esc only until the answer arrives.
        return false;
    }
    if ctrl && key.code == KeyCode::Char('u') {
        app.attach_prompt.input.clear();
        app.attach_prompt.completions.clear();
        return true;
    }
    if ctrl {
        return false;
    }
    match key.code {
        KeyCode::Enter => {
            if app.attach_prompt.as_text {
                return insert_as_text(app, now);
            }
            let Some(target) = app.attach_prompt.target.clone() else {
                close(app);
                return true;
            };
            let input = app.attach_prompt.input.clone();
            if input.trim().is_empty() {
                app.notice = Some("Type a file path first.".to_owned());
                return true;
            }
            let id = app.next_attach_id();
            app.attach_prompt.pending = Some(id);
            app.attach_prompt.completions.clear();
            app.attach_jobs.push(crate::attach::Job::InspectPrompt {
                id,
                target,
                input,
            });
            true
        }
        KeyCode::Tab => {
            let Some(target) = app.attach_prompt.target.clone() else {
                close(app);
                return true;
            };
            let input = app.attach_prompt.input.clone();
            let id = app.next_attach_id();
            app.attach_prompt.completion_id = id;
            app.attach_prompt.completions.clear();
            app.attach_jobs.push(crate::attach::Job::Complete {
                id,
                target,
                input,
            });
            true
        }
        KeyCode::Backspace => {
            if app.attach_prompt.input.pop().is_some() {
                app.attach_prompt.completions.clear();
                true
            } else {
                false
            }
        }
        KeyCode::Char(c) if !c.is_control() => {
            app.attach_prompt.input.push(c);
            app.attach_prompt.completions.clear();
            true
        }
        _ => false,
    }
}

fn insert_as_text(app: &mut App, now: Instant) -> bool {
    let Some(target) = app.attach_prompt.target.clone() else {
        close(app);
        return true;
    };
    let text = app.attach_prompt.input.clone();
    close(app);
    if !text.is_empty() {
        app.insert_composer_text_for(&target, &text, now);
    }
    true
}

pub fn paste_into_prompt(app: &mut App, pasted: String) -> bool {
    if app.attach_prompt.pending.is_some() {
        return false;
    }
    let cleaned: String = pasted
        .chars()
        .map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c })
        .collect();
    if cleaned.is_empty() {
        return false;
    }
    app.attach_prompt.input.push_str(&cleaned);
    app.attach_prompt.completions.clear();
    true
}

pub fn draw(frame: &mut Frame, app: &App) {
    if !app.attach_prompt.open {
        return;
    }
    let completion_rows = app.attach_prompt.completions.len();
    let Some((rect, inner)) = geometry(app.width, app.height, completion_rows) else {
        return;
    };
    let target_title = app
        .attach_prompt
        .target
        .as_ref()
        .and_then(|key| app.pane_for_key(key))
        .map(|pane| {
            if pane.row.title.trim().is_empty() {
                pane.row.key.id.clone()
            } else {
                pane.row.title.clone()
            }
        })
        .unwrap_or_else(|| "(no conversation)".to_owned());
    let kind = if app.attach_prompt.as_text {
        "Insert path as text"
    } else {
        "Attach a file"
    };
    frame.render_widget(Clear, rect);
    let title = format!(" {kind} · {target_title} ");
    let block = Block::bordered()
        .title(text::truncate(
            &title,
            usize::from(rect.width.saturating_sub(2)).max(1),
        ))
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
        Span::raw(app.attach_prompt.input.clone()),
        Span::styled("▌", Style::default().fg(Color::Cyan)),
    ]);
    frame.render_widget(
        Paragraph::new(input),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let status = if app.attach_prompt.pending.is_some() {
        "Checking…".to_owned()
    } else if app.attach_prompt.as_text {
        "Enter insert path as text  Tab complete  Esc cancel".to_owned()
    } else {
        "Enter attach  Ctrl+Enter text  Tab complete  Esc cancel".to_owned()
    };
    frame.render_widget(
        Paragraph::new(text::truncate(&status, width)).style(Style::default().fg(Color::DarkGray)),
        Rect::new(inner.x, inner.y + 1, inner.width, 1),
    );
    let rows_left = usize::from(inner.height.saturating_sub(2));
    for (offset, candidate) in app
        .attach_prompt
        .completions
        .iter()
        .take(rows_left)
        .enumerate()
    {
        frame.render_widget(
            Paragraph::new(text::truncate(candidate, width))
                .style(Style::default().fg(Color::Gray)),
            Rect::new(inner.x, inner.y + 2 + offset as u16, inner.width, 1),
        );
    }
}
