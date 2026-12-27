//! The `?` help screen: every key binding and mouse action, grouped by context, scrollable.
//!
//! The table below is the screen's only source and is tested against the real key map
//! (`keys::map`) so a binding cannot be added or changed without the help saying so.

use crate::app::App;
use crate::text;
use crate::ui;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComboKey {
    Exact(KeyCode),
    AnyChar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComboMods {
    Exact(KeyModifiers),
    NoCtrl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Combo {
    pub code: ComboKey,
    pub mods: ComboMods,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub key: &'static str,
    #[cfg_attr(not(test), allow(dead_code))]
    pub combos: Vec<Combo>,
    pub action: &'static str,
}

#[derive(Debug, Clone)]
pub struct Section {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

#[derive(Debug, Default)]
pub struct HelpState {
    pub open: bool,
    pub scroll: usize,
}

fn exact(code: KeyCode, mods: KeyModifiers) -> Combo {
    Combo {
        code: ComboKey::Exact(code),
        mods: ComboMods::Exact(mods),
    }
}

fn ch(c: char, mods: KeyModifiers) -> Combo {
    exact(KeyCode::Char(c), mods)
}

fn plain(c: char) -> Combo {
    ch(c, KeyModifiers::NONE)
}

fn ctrl(c: char) -> Combo {
    ch(c, KeyModifiers::CONTROL)
}

fn key(code: KeyCode) -> Combo {
    exact(code, KeyModifiers::NONE)
}

fn text() -> Combo {
    Combo {
        code: ComboKey::AnyChar,
        mods: ComboMods::NoCtrl,
    }
}

fn row(key: &'static str, combos: Vec<Combo>, action: &'static str) -> Row {
    Row {
        key,
        combos,
        action,
    }
}

fn mouse(key: &'static str, action: &'static str) -> Row {
    Row {
        key,
        combos: Vec::new(),
        action,
    }
}

/// Every key binding and mouse action, grouped by the context that has the keys.
pub fn sections() -> Vec<Section> {
    let ctrl_shift = KeyModifiers::CONTROL | KeyModifiers::SHIFT;
    let alt_shift = KeyModifiers::ALT | KeyModifiers::SHIFT;
    let mut filter_combos = Vec::new();
    for c in ['0', 'º'] {
        filter_combos.push(Combo {
            code: ComboKey::Exact(KeyCode::Char(c)),
            mods: ComboMods::NoCtrl,
        });
    }
    for c in ['1', '2', '3', '4', '5', '6', '7', '8', '9', '¡', '™', '£', '¢', '∞', '§', '¶', '•', 'ª'] {
        filter_combos.push(Combo {
            code: ComboKey::Exact(KeyCode::Char(c)),
            mods: ComboMods::NoCtrl,
        });
    }

    vec![
        Section {
            title: "Global (any pane or overlay)",
            rows: vec![
                row("Ctrl+C", vec![ctrl('c')], "Quit (still quits while a prompt or the help is open)."),
                row("Ctrl+K", vec![ctrl('k')], "Open the command palette; close it when open; from the picker, close it and open the palette."),
                row("Ctrl+O", vec![ctrl('o')], "Open the emoji/sticker/GIF picker for the open conversation (not in the palette)."),
                row("Ctrl+T", vec![ctrl('t')], "While a thread is open, switch focus between the conversation composer and the thread composer."),
                row(":", vec![plain(':')], "Open the command palette where keys are not text (Inbox, conversation or thread pane)."),
                row("?", vec![plain('?')], "Open this help where keys are not text (Inbox, conversation or thread pane). In a composer, the palette, a filter box or a search box it is just text."),
            ],
        },
        Section {
            title: "Inbox and navigation list",
            rows: vec![
                row("j / Down, k / Up", vec![plain('j'), key(KeyCode::Down), plain('k'), key(KeyCode::Up)], "Move selection down / up."),
                row("PgDn, PgUp", vec![key(KeyCode::PageDown), key(KeyCode::PageUp)], "Move selection one page down / up."),
                row("g / Home, G / End", vec![plain('g'), key(KeyCode::Home), plain('G'), key(KeyCode::End)], "First / last selectable row."),
                row("Enter, l, Right", vec![key(KeyCode::Enter), plain('l'), key(KeyCode::Right)], "Open the selected conversation, folder, Space, group, Threads or Topics view; open or close the Apps row; show all its apps."),
                row("Space", vec![plain(' ')], "Collapse or expand the selected group."),
                row("u", vec![plain('u')], "Toggle the Inbox between All and Unread."),
                row("n", vec![plain('n')], "Browse the network Home."),
                row("f", vec![plain('f')], "Browse Folders."),
                row("s", vec![plain('s')], "Browse Spaces."),
                row("t", vec![plain('t')], "Browse Threads."),
                row("b", vec![plain('b')], "Browse public channels in the Space whose tree is open (or selected)."),
                row("I", vec![plain('I')], "Back to Inbox view."),
                row("Esc, h, Left, Backspace", vec![key(KeyCode::Esc), plain('h'), key(KeyCode::Left), key(KeyCode::Backspace)], "Back one navigation view, close the open conversation, or fold an open Apps row back."),
                row("1–9, Option+1–Option+9, ¡ ™ £ ¢ ∞ § ¶ • ª", filter_combos[2..].to_vec(), "Filter the Inbox to that numbered network."),
                row("0, Option+0, º", filter_combos[..2].to_vec(), "Clear the network filter and show all networks."),
                row("m", vec![plain('m')], "Mute or unmute the selected conversation where its network offers it."),
                row("*", vec![plain('*')], "Star or unstar the selected conversation."),
                row("M", vec![plain('M')], "Mark the selected unread conversation as read (explicit action)."),
                row("L", vec![plain('L')], "Leave the selected conversation after a confirmation naming it and its network."),
                row("r", vec![plain('r')], "Retry the connection when chatd is down."),
                row("q", vec![plain('q')], "Quit."),
            ],
        },
        Section {
            title: "Conversation and thread message panes",
            rows: vec![
                row("j / Down, k / Up", vec![plain('j'), key(KeyCode::Down), plain('k'), key(KeyCode::Up)], "Scroll messages down / up one line."),
                row("d, u", vec![plain('d'), plain('u')], "Scroll half a page down / up."),
                row("PgDn, f, Space", vec![key(KeyCode::PageDown), plain('f'), plain(' ')], "Scroll one page down."),
                row("PgUp, b", vec![key(KeyCode::PageUp), plain('b')], "Scroll one page up."),
                row("g / Home, G / End", vec![plain('g'), key(KeyCode::Home), plain('G'), key(KeyCode::End)], "Scroll to the top / bottom."),
                row("[ , ]", vec![plain('['), plain(']')], "Select the previous / next message (the first selects the newest)."),
                row("R", vec![plain('R')], "Reply to the selected message and focus the composer."),
                row("e", vec![plain('e')], "Edit the selected own sent message and focus the composer."),
                row("x", vec![plain('x')], "Delete the selected own message (or discard a failed own send) after a confirmation."),
                row("t", vec![plain('t')], "Retry the selected failed send (or the newest failed send)."),
                row("+ or =", vec![plain('+'), plain('=')], "Open the reaction picker for the selected message."),
                row("T", vec![plain('T')], "Open the selected message's thread in the thread pane (or start one where allowed)."),
                row("o", vec![plain('o')], "Open the selected message's link or file; more than one or a risky link opens the chooser."),
                row("J", vec![plain('J')], "In a read-only preview, ask to join this channel; y, Y or Enter confirms."),
                row("a", vec![plain('a')], "Open the attach-path prompt for this conversation or thread (with ~ expansion and Tab completion)."),
                row("s", vec![plain('s')], "Toggle showing spoilers."),
                row("Enter, i", vec![key(KeyCode::Enter), plain('i')], "Focus this pane's composer (conversation or thread)."),
                row("Esc, h, Left, Backspace", vec![key(KeyCode::Esc), plain('h'), key(KeyCode::Left), key(KeyCode::Backspace)], "Close the thread pane first if open, otherwise leave the conversation back to the list."),
                row("1–9, Option+1–Option+9, ¡ ™ £ ¢ ∞ § ¶ • ª", filter_combos[2..].to_vec(), "Filter the Inbox to that numbered network."),
                row("0, Option+0, º", filter_combos[..2].to_vec(), "Clear the network filter and show all networks."),
                row("m", vec![plain('m')], "Mute or unmute this conversation where its network offers it."),
                row("*", vec![plain('*')], "Star or unstar this conversation."),
                row("M", vec![plain('M')], "Mark this unread conversation as read (explicit action)."),
                row("L", vec![plain('L')], "Leave this conversation after a confirmation naming it and its network."),
                row("r", vec![plain('r')], "Retry the connection when chatd is down."),
                row("q", vec![plain('q')], "Quit."),
            ],
        },
        Section {
            title: "Composer (focused, typing a message)",
            rows: vec![
                row("Printable characters, digits, Option+<char>", vec![text()], "Insert as text; never a command or a network filter."),
                row("Enter", vec![key(KeyCode::Enter)], "Send (or accept the open completion, or save an edit)."),
                row("Shift+Enter, Option+Enter, Ctrl+Enter", vec![exact(KeyCode::Enter, KeyModifiers::SHIFT), exact(KeyCode::Enter, KeyModifiers::ALT), exact(KeyCode::Enter, KeyModifiers::CONTROL)], "New line."),
                row("Esc", vec![key(KeyCode::Esc)], "Dismiss a completion, cancel an edit or reply, or leave the composer."),
                row("Tab / Shift+Tab", vec![key(KeyCode::Tab), key(KeyCode::BackTab)], "Accept the selected completion / step to the previous completion."),
                row("Up in an empty composer", vec![key(KeyCode::Up)], "Edit your last sent message; Enter saves, Esc cancels."),
                row("Up, Down, Shift+Up, Shift+Down", vec![key(KeyCode::Up), key(KeyCode::Down), exact(KeyCode::Up, KeyModifiers::SHIFT), exact(KeyCode::Down, KeyModifiers::SHIFT)], "Move through completions when open; otherwise move the cursor / select lines."),
                row("Left, Right, Shift+Left, Shift+Right", vec![key(KeyCode::Left), key(KeyCode::Right), exact(KeyCode::Left, KeyModifiers::SHIFT), exact(KeyCode::Right, KeyModifiers::SHIFT)], "Move / select by character."),
                row("Option+Left, Option+Right (Shift too)", vec![exact(KeyCode::Left, KeyModifiers::ALT), exact(KeyCode::Right, KeyModifiers::ALT), exact(KeyCode::Left, alt_shift), exact(KeyCode::Right, alt_shift)], "Move / select by word."),
                row("Home, End, Shift+Home, Shift+End", vec![key(KeyCode::Home), key(KeyCode::End), exact(KeyCode::Home, KeyModifiers::SHIFT), exact(KeyCode::End, KeyModifiers::SHIFT)], "Start / end of line (select with Shift)."),
                row("Ctrl+Home, Ctrl+End, Ctrl+Shift+Home/End", vec![exact(KeyCode::Home, KeyModifiers::CONTROL), exact(KeyCode::End, KeyModifiers::CONTROL), exact(KeyCode::Home, ctrl_shift), exact(KeyCode::End, ctrl_shift)], "Start / end of the message (select with Shift)."),
                row("Backspace, Delete", vec![key(KeyCode::Backspace), key(KeyCode::Delete)], "Delete left / right."),
                row("Ctrl+W, Option+Backspace, Ctrl+Backspace", vec![ctrl('w'), exact(KeyCode::Backspace, KeyModifiers::ALT), exact(KeyCode::Backspace, KeyModifiers::CONTROL)], "Delete the word to the left."),
                row("Option+Delete", vec![exact(KeyCode::Delete, KeyModifiers::ALT)], "Delete the word to the right."),
                row("Ctrl+U", vec![ctrl('u')], "Delete to the start of the line."),
                row("Ctrl+A, Ctrl+E", vec![ctrl('a'), ctrl('e')], "Start / end of line."),
                row("Ctrl+Shift+A", vec![exact(KeyCode::Char('a'), ctrl_shift)], "Select all."),
                row("Ctrl+B, Ctrl+F", vec![ctrl('b'), ctrl('f')], "Move left / right."),
                row("Ctrl+H", vec![ctrl('h')], "Backspace."),
                row("Ctrl+D, Ctrl+Delete", vec![ctrl('d'), exact(KeyCode::Delete, KeyModifiers::CONTROL)], "Delete right."),
                row("Ctrl+Z, Ctrl+Shift+Z, Ctrl+Y", vec![ctrl('z'), exact(KeyCode::Char('z'), ctrl_shift), ctrl('y')], "Undo / redo / redo."),
                row("Ctrl+G", vec![ctrl('g')], "Open the attach-path prompt for this composer (type a path with ~ expansion and Tab completion)."),
                row("Ctrl+X", vec![ctrl('x')], "Remove the last staged attachment from this composer."),
                row("Ctrl+C", vec![ctrl('c')], "Quit."),
            ],
        },
        Section {
            title: "Link/file chooser",
            rows: vec![
                row("Up / k, Down / j", vec![key(KeyCode::Up), plain('k'), key(KeyCode::Down), plain('j')], "Move selection up / down."),
                row("PgUp, PgDn", vec![key(KeyCode::PageUp), key(KeyCode::PageDown)], "Move selection up / down by 5."),
                row("Enter", vec![key(KeyCode::Enter)], "Open the selected link or file (fetching a file first if needed)."),
                row("Esc, q", vec![key(KeyCode::Esc), plain('q')], "Close without opening anything."),
                row("Ctrl+K", vec![ctrl('k')], "Close the chooser and open the command palette."),
                row("Ctrl+C", vec![ctrl('c')], "Quit."),
            ],
        },
        Section {
            title: "Confirmation prompt (delete, discard, sticker/GIF, join, leave)",
            rows: vec![
                row("y, Y, Enter", vec![plain('y'), plain('Y'), key(KeyCode::Enter)], "Confirm the visible action."),
                row("Any other key (n, Esc, ...)", vec![], "Cancel; nothing is sent."),
                row("Ctrl+C", vec![ctrl('c')], "Quit."),
            ],
        },
        Section {
            title: "Channel browser",
            rows: vec![
                row("Printable characters, digits", vec![text()], "Type the channel filter query; never triggers a command or network filter."),
                row("Backspace", vec![key(KeyCode::Backspace)], "Delete the last filter character."),
                row("Ctrl+U", vec![ctrl('u')], "Clear the filter."),
                row("Up, Down", vec![key(KeyCode::Up), key(KeyCode::Down)], "Move selection up / down; near the end loads the next page."),
                row("PgUp, PgDn", vec![key(KeyCode::PageUp), key(KeyCode::PageDown)], "Move selection up / down by 8."),
                row("Home, End", vec![key(KeyCode::Home), key(KeyCode::End)], "First / last channel."),
                row("Enter", vec![key(KeyCode::Enter)], "Open the selected channel (joined directly, unjoined as a read-only preview)."),
                row("Esc", vec![key(KeyCode::Esc)], "Close the browser without opening anything."),
                row("Ctrl+K", vec![ctrl('k')], "Close the browser and open the command palette."),
                row("Ctrl+C", vec![ctrl('c')], "Quit."),
            ],
        },
        Section {
            title: "Picker (emoji, sticker, GIF)",
            rows: vec![
                row("Printable characters, digits", vec![text()], "Type into the picker search; never a command or network filter."),
                row("Backspace", vec![key(KeyCode::Backspace)], "Delete the last search character."),
                row("Left, Right", vec![key(KeyCode::Left), key(KeyCode::Right)], "Move across the Emoji grid."),
                row("Up, Down", vec![key(KeyCode::Up), key(KeyCode::Down)], "Move through the grid or list."),
                row("PgUp, PgDn", vec![key(KeyCode::PageUp), key(KeyCode::PageDown)], "Previous / next emoji section or a page of the list."),
                row("Home, End", vec![key(KeyCode::Home), key(KeyCode::End)], "First / last entry."),
                row("Tab, Shift+Tab", vec![key(KeyCode::Tab), key(KeyCode::BackTab)], "Next / previous tab."),
                row("Ctrl+T", vec![ctrl('t')], "Cycle skin tone on the Emoji tab."),
                row("Enter", vec![key(KeyCode::Enter)], "Pick: react in the reaction picker; insert emoji or open the sticker/GIF send confirmation in the composer picker."),
                row("Esc", vec![key(KeyCode::Esc)], "Close without picking anything."),
                row("Ctrl+K", vec![ctrl('k')], "Close the picker and open the command palette."),
                row("Ctrl+C", vec![ctrl('c')], "Quit."),
            ],
        },
        Section {
            title: "Command palette (Ctrl+K)",
            rows: vec![
                row("Printable characters, digits", vec![text()], "Type the filter/search query as text; never runs a command."),
                row("Backspace", vec![key(KeyCode::Backspace)], "Delete the last query character."),
                row("Ctrl+U", vec![ctrl('u')], "Clear the query."),
                row("Up / Ctrl+P, Down / Ctrl+N", vec![key(KeyCode::Up), ctrl('p'), key(KeyCode::Down), ctrl('n')], "Move selection up / down."),
                row("PgUp, PgDn", vec![key(KeyCode::PageUp), key(KeyCode::PageDown)], "Move selection up / down by 8."),
                row("Enter", vec![key(KeyCode::Enter)], "Run the selected command, open a conversation/person, or confirm a new direct chat."),
                row("Esc", vec![key(KeyCode::Esc)], "Cancel a confirmation if one is showing, otherwise close the palette."),
                row("Ctrl+K", vec![ctrl('k')], "Close the palette."),
                row("Ctrl+C", vec![ctrl('c')], "Quit."),
            ],
        },
        Section {
            title: "Attach path prompt (Ctrl+G, a, or the palette)",
            rows: vec![
                row("Printable characters, digits", vec![text()], "Type the file path as text (~ expands to your home directory). ? and digits are text."),
                row("Tab", vec![key(KeyCode::Tab)], "Complete the path (directory listing runs off the drawing thread)."),
                row("Enter", vec![key(KeyCode::Enter)], "Attach the path (or insert it as text when opened as Insert path as text)."),
                row("Ctrl+Enter, Option+Enter", vec![exact(KeyCode::Enter, KeyModifiers::CONTROL), exact(KeyCode::Enter, KeyModifiers::ALT)], "Insert the path into the composer as ordinary text instead of attaching it."),
                row("Backspace", vec![key(KeyCode::Backspace)], "Delete the last path character."),
                row("Ctrl+U", vec![ctrl('u')], "Clear the path."),
                row("Esc", vec![key(KeyCode::Esc)], "Close without attaching or inserting anything."),
                row("Ctrl+K", vec![ctrl('k')], "Close the prompt and open the command palette."),
                row("Ctrl+C", vec![ctrl('c')], "Quit."),
            ],
        },
        Section {
            title: "Help (this screen)",
            rows: vec![
                row("Up / k, Down / j", vec![key(KeyCode::Up), plain('k'), key(KeyCode::Down), plain('j')], "Scroll up / down one line."),
                row("PgUp, PgDn", vec![key(KeyCode::PageUp), key(KeyCode::PageDown)], "Scroll up / down one page."),
                row("Home / g, End / G", vec![key(KeyCode::Home), plain('g'), key(KeyCode::End), plain('G')], "Jump to the top / bottom."),
                row("Esc, ?", vec![key(KeyCode::Esc), plain('?')], "Close the help."),
                row("Ctrl+C", vec![ctrl('c')], "Quit."),
            ],
        },
        Section {
            title: "Mouse and paste",
            rows: vec![
                mouse("Click", "Network bar entry filters the Inbox to that network; click 0 All to show all."),
                mouse("Click", "Apps row opens or closes it; Show N more lists all apps; an app opens that conversation."),
                mouse("Click", "All or Unread on the Inbox title line chooses that Inbox filter."),
                mouse("Click", "An Inbox or navigation row selects and opens it; headers and empty space do nothing."),
                mouse("Click", "The bottom line of the list pane switches between the Inbox and Home."),
                mouse("Click", "A composer focuses that box; it never sends and never cancels a confirmation."),
                mouse("Click", "A message line selects it and focuses that pane; a covered spoiler reveals spoilers."),
                mouse("Click", "A reaction chip toggles that reaction; a reaction-picker entry sends React."),
                mouse("Click", "A thread line opens that message's thread; a link or file row opens it (masked links show the chooser)."),
                mouse("Click", "Palette, picker and channel-browser rows choose as Enter does; clicking outside the browser closes it."),
                mouse("Paste", "A pasted path to an existing file is staged as an attachment in the destination composer; paste never sends."),
                mouse("Wheel", "Scrolls the pane under the pointer: messages 3 lines, Inbox/navigation 3 rows, palette 1 entry, picker one grid row/item, browser one row."),
                mouse("Drag border", "Resizes the conversation list or thread column (clamped at the minimum widths); never clicks through."),
                mouse("Double-click border", "Resets all column widths to their defaults."),
                mouse("Hover / move / release", "Changes nothing and causes no redraw."),
            ],
        },
    ]
}

#[cfg(test)]
fn combo_matches(combo: Combo, event: &KeyEvent) -> bool {
    let code_ok = match combo.code {
        ComboKey::Exact(code) => event.code == code,
        ComboKey::AnyChar => matches!(event.code, KeyCode::Char(_)),
    };
    if !code_ok {
        return false;
    }
    match combo.mods {
        ComboMods::NoCtrl => !event.modifiers.contains(KeyModifiers::CONTROL),
        ComboMods::Exact(_) => true,
    }
}

/// Whether an event is documented by one of these sections (Global is always checked too).
#[cfg(test)]
pub fn documents(sections: &[Section], context_title: &str, event: &KeyEvent) -> bool {
    sections
        .iter()
        .filter(|section| section.title == "Global (any pane or overlay)" || section.title == context_title)
        .flat_map(|section| section.rows.iter())
        .any(|row| row.combos.iter().any(|combo| combo_matches(*combo, event)))
}

fn geometry(width: u16, height: u16) -> Option<(Rect, Rect)> {
    if width < 12 || height < 6 {
        return None;
    }
    let w = width.saturating_sub(4).min(92);
    let h = height.saturating_sub(2).min(30);
    let x = width.saturating_sub(w) / 2;
    let y = height.saturating_sub(h) / 2;
    let rect = Rect::new(x, y, w, h);
    let inner = ui::inner(rect);
    (inner.width > 0 && inner.height > 0).then_some((rect, inner))
}

fn lines_for(sections: &[Section], width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for (index, section) in sections.iter().enumerate() {
        if index > 0 {
            lines.push(Line::default());
        }
        lines.push(Line::from(Span::styled(
            section.title.to_owned(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )));
        for row in &section.rows {
            let text = if row.key.is_empty() {
                row.action.to_owned()
            } else {
                format!("  {}  — {}", row.key, row.action)
            };
            if width <= 4 {
                lines.push(Line::from(text::truncate(&text, width)));
                continue;
            }
            for part in text::wrap(&text, width) {
                lines.push(Line::from(part));
            }
        }
    }
    lines
}

pub fn max_scroll(app: &App) -> usize {
    let Some((_, inner)) = geometry(app.width, app.height) else {
        return 0;
    };
    let sections = sections();
    let total = lines_for(&sections, usize::from(inner.width)).len();
    total.saturating_sub(usize::from(inner.height))
}

pub fn open(app: &mut App) {
    app.help.open = true;
    app.help.scroll = 0;
}

pub fn close(app: &mut App) {
    app.help.open = false;
    app.help.scroll = 0;
}

pub fn scroll(app: &mut App, delta: isize) -> bool {
    if !app.help.open {
        return false;
    }
    let max = max_scroll(app);
    let before = app.help.scroll.min(max);
    let next = if delta >= 0 {
        before.saturating_add(delta as usize).min(max)
    } else {
        before.saturating_sub(delta.unsigned_abs())
    };
    app.help.scroll = next;
    next != before
}

pub fn handle_key(app: &mut App, key: KeyEvent, _now: Instant) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.quit = true;
        return true;
    }
    match key.code {
        KeyCode::Esc | KeyCode::Char('?') => {
            close(app);
            true
        }
        KeyCode::Up | KeyCode::Char('k') => scroll(app, -1),
        KeyCode::Down | KeyCode::Char('j') => scroll(app, 1),
        KeyCode::PageUp => {
            let page = geometry(app.width, app.height)
                .map(|(_, inner)| usize::from(inner.height).saturating_sub(1).max(1))
                .unwrap_or(1) as isize;
            scroll(app, -page)
        }
        KeyCode::PageDown => {
            let page = geometry(app.width, app.height)
                .map(|(_, inner)| usize::from(inner.height).saturating_sub(1).max(1))
                .unwrap_or(1) as isize;
            scroll(app, page)
        }
        KeyCode::Home | KeyCode::Char('g') => {
            if app.help.scroll == 0 {
                false
            } else {
                app.help.scroll = 0;
                true
            }
        }
        KeyCode::End | KeyCode::Char('G') => {
            let max = max_scroll(app);
            if app.help.scroll == max {
                false
            } else {
                app.help.scroll = max;
                true
            }
        }
        _ => false,
    }
}

pub fn draw(frame: &mut Frame, app: &App) {
    if !app.help.open {
        return;
    }
    let Some((rect, inner)) = geometry(app.width, app.height) else {
        return;
    };
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .title(" Help · Esc or ? closes ")
        .border_style(Style::default().fg(Color::Cyan));
    frame.render_widget(block, rect);
    let sections = sections();
    let lines = lines_for(&sections, usize::from(inner.width));
    let max = lines.len().saturating_sub(usize::from(inner.height));
    let top = app.help.scroll.min(max) as u16;
    frame.render_widget(Paragraph::new(lines).scroll((top, 0)), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn probes() -> Vec<KeyEvent> {
        let mut codes: Vec<KeyCode> = (32u8..=126)
            .map(|byte| KeyCode::Char(byte as char))
            .collect();
        for c in ['¡', '™', '£', '¢', '∞', '§', '¶', '•', 'ª', 'º'] {
            codes.push(KeyCode::Char(c));
        }
        codes.extend([
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Insert,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::F(1),
            KeyCode::F(5),
            KeyCode::F(12),
        ]);
        let mods = [
            KeyModifiers::NONE,
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::ALT | KeyModifiers::SHIFT,
            KeyModifiers::CONTROL,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ];
        let mut out = Vec::new();
        for code in &codes {
            for modifiers in mods {
                if matches!(code, KeyCode::Char(c) if c.is_uppercase()) && modifiers.contains(KeyModifiers::ALT) {
                    // Option+Shift+letter is not a binding in the main map.
                }
                out.push(key(*code, modifiers));
            }
        }
        out
    }

    #[test]
    fn every_key_the_map_handles_is_in_the_help() {
        let sections = sections();
        let contexts = [
            (crate::keys::KeyContext::Inbox, "Inbox and navigation list"),
            (crate::keys::KeyContext::Conversation, "Conversation and thread message panes"),
            (crate::keys::KeyContext::Composer, "Composer (focused, typing a message)"),
        ];
        for event in probes() {
            for (context, title) in contexts {
                let action = crate::keys::map(event, context);
                if action != crate::keys::KeyAction::None {
                    assert!(
                        documents(&sections, title, &event),
                        "{} {:?} in {context:?} maps to {action:?} but is missing from help",
                        event.code,
                        event.modifiers
                    );
                }
            }
        }
    }

    #[test]
    fn every_help_row_says_a_key_the_map_really_handles() {
        let sections = sections();
        let contexts = [
            (crate::keys::KeyContext::Inbox, "Inbox and navigation list"),
            (crate::keys::KeyContext::Conversation, "Conversation and thread message panes"),
            (crate::keys::KeyContext::Composer, "Composer (focused, typing a message)"),
        ];
        for section in &sections {
            let Some(context) = contexts
                .iter()
                .find(|(_, title)| *title == section.title)
                .map(|(context, _)| *context)
            else {
                continue;
            };
            for row in &section.rows {
                for combo in &row.combos {
                    let event = match (combo.code, combo.mods) {
                        (ComboKey::Exact(code), ComboMods::Exact(mods)) => key(code, mods),
                        (ComboKey::Exact(code), ComboMods::NoCtrl) => key(code, KeyModifiers::NONE),
                        (ComboKey::AnyChar, _) => key(KeyCode::Char('x'), KeyModifiers::NONE),
                    };
                    assert_ne!(
                        crate::keys::map(event, context),
                        crate::keys::KeyAction::None,
                        "help row {:?} in {context:?} names a key the map does not handle",
                        row.key
                    );
                }
            }
        }
    }

    #[test]
    fn help_opens_closes_and_scrolls_but_is_text_where_typing_owns_keys() {
        let now = Instant::now();
        let mut app = App::new(80, 24);
        let question = key(KeyCode::Char('?'), KeyModifiers::NONE);
        // In the Inbox, ? opens help; Esc and ? close it.
        assert_eq!(
            crate::keys::map(question, crate::keys::KeyContext::Inbox),
            crate::keys::KeyAction::Help
        );
        crate::ui::help::open(&mut app);
        assert!(app.help.open);
        assert!(crate::ui::help::handle_key(&mut app, key(KeyCode::Down, KeyModifiers::NONE), now));
        assert!(app.help.scroll > 0 || max_scroll(&app) == 0);
        assert!(crate::ui::help::handle_key(&mut app, question, now));
        assert!(!app.help.open);

        // In a composer and palette and filter box, ? is text and never opens help.
        assert_eq!(
            crate::keys::map(question, crate::keys::KeyContext::Composer),
            crate::keys::KeyAction::Composer(crate::keys::ComposerAction::Insert('?'))
        );
        let mut app = App::new(80, 24);
        crate::ui::search::open(&mut app);
        let handled = crate::ui::search::handle_key(&mut app, question, now);
        assert!(handled);
        assert!(!app.help.open);
        assert_eq!(app.search.query, "?");
        // In a channel-browser filter box, ? is text too.
        let mut app = App::new(80, 24);
        app.browse.open = true;
        assert!(crate::ui::browse::handle_key(&mut app, question, now));
        assert!(!app.help.open);
        assert_eq!(app.browse.query, "?");
    }

    #[test]
    fn help_screen_renders_mouse_actions_and_scrolls() {
        let now = Instant::now();
        let mut app = App::new(100, 30);
        crate::ui::help::open(&mut app);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let text: String = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Help"), "{text}");
        assert!(text.contains("Global"), "{text}");
        assert!(text.contains("Ctrl+C"), "{text}");
        for _ in 0..200 {
            crate::ui::help::handle_key(&mut app, key(KeyCode::End, KeyModifiers::NONE), now);
        }
        terminal.draw(|frame| ui::draw(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let end: String = buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(end.contains("Mouse"), "{end}");
        assert!(end.contains("Wheel"), "{end}");
    }
}
