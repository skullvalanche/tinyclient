//! The key map. Phase 1 only navigates the inbox and reads one conversation; Phase 2 tasks add
//! their keys here and handle the new `KeyAction` variants in `app.rs`.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Which pane has the keys now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyContext {
    Inbox,
    Conversation,
}

/// How far one scroll or selection step moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollStep {
    Line,
    HalfPage,
    Page,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    None,
    Quit,
    Retry,
    Back,
    SelectPrev,
    SelectNext,
    SelectPagePrev,
    SelectPageNext,
    SelectFirst,
    SelectLast,
    OpenSelected,
    ScrollUp(ScrollStep),
    ScrollDown(ScrollStep),
    ScrollTop,
    ScrollBottom,
}

/// Turns one key event into an action. Release events and unknown keys do nothing.
pub fn map(key: KeyEvent, context: KeyContext) -> KeyAction {
    if key.kind == KeyEventKind::Release {
        return KeyAction::None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return KeyAction::Quit;
    }
    match context {
        KeyContext::Inbox => match key.code {
            KeyCode::Char('q') => KeyAction::Quit,
            KeyCode::Char('r') => KeyAction::Retry,
            KeyCode::Char('j') | KeyCode::Down => KeyAction::SelectNext,
            KeyCode::Char('k') | KeyCode::Up => KeyAction::SelectPrev,
            KeyCode::PageDown => KeyAction::SelectPageNext,
            KeyCode::PageUp => KeyAction::SelectPagePrev,
            KeyCode::Char('g') | KeyCode::Home => KeyAction::SelectFirst,
            KeyCode::Char('G') | KeyCode::End => KeyAction::SelectLast,
            KeyCode::Enter | KeyCode::Char('l') | KeyCode::Right => KeyAction::OpenSelected,
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => KeyAction::Back,
            _ => KeyAction::None,
        },
        KeyContext::Conversation => match key.code {
            KeyCode::Char('q') => KeyAction::Quit,
            KeyCode::Char('r') => KeyAction::Retry,
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => KeyAction::Back,
            KeyCode::Char('j') | KeyCode::Down => KeyAction::ScrollDown(ScrollStep::Line),
            KeyCode::Char('k') | KeyCode::Up => KeyAction::ScrollUp(ScrollStep::Line),
            KeyCode::Char('d') => KeyAction::ScrollDown(ScrollStep::HalfPage),
            KeyCode::Char('u') => KeyAction::ScrollUp(ScrollStep::HalfPage),
            KeyCode::PageDown | KeyCode::Char('f') | KeyCode::Char(' ') => {
                KeyAction::ScrollDown(ScrollStep::Page)
            }
            KeyCode::PageUp | KeyCode::Char('b') => KeyAction::ScrollUp(ScrollStep::Page),
            KeyCode::Char('g') | KeyCode::Home => KeyAction::ScrollTop,
            KeyCode::Char('G') | KeyCode::End => KeyAction::ScrollBottom,
            _ => KeyAction::None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn control_c_quits_in_both_panes() {
        for context in [KeyContext::Inbox, KeyContext::Conversation] {
            assert_eq!(
                map(key(KeyCode::Char('c'), KeyModifiers::CONTROL), context),
                KeyAction::Quit
            );
        }
    }

    #[test]
    fn navigation_keys_differ_by_pane() {
        assert_eq!(
            map(key(KeyCode::Char('j'), KeyModifiers::NONE), KeyContext::Inbox),
            KeyAction::SelectNext
        );
        assert_eq!(
            map(key(KeyCode::Char('j'), KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::ScrollDown(ScrollStep::Line)
        );
        assert_eq!(
            map(key(KeyCode::Char('G'), KeyModifiers::SHIFT), KeyContext::Conversation),
            KeyAction::ScrollBottom
        );
        assert_eq!(
            map(key(KeyCode::Esc, KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::Back
        );
        assert_eq!(
            map(key(KeyCode::PageUp, KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::ScrollUp(ScrollStep::Page)
        );
    }

    #[test]
    fn release_events_do_nothing() {
        let mut event = key(KeyCode::Char('q'), KeyModifiers::NONE);
        event.kind = KeyEventKind::Release;
        assert_eq!(map(event, KeyContext::Inbox), KeyAction::None);
    }
}
