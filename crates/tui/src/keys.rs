//! The key map. Phase 1 navigates the inbox and reads one conversation, with Option+number
//! filtering the inbox by network; Phase 2 tasks add their keys here and handle the new
//! `KeyAction` variants in `app.rs`.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Which pane has the keys now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyContext {
    Inbox,
    Conversation,
}

impl KeyContext {
    /// Whether a text field owns the keyboard. Phase 1 has no editable text input yet.
    pub fn text_input_focused(self) -> bool {
        match self {
            KeyContext::Inbox | KeyContext::Conversation => false,
        }
    }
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
    ToggleCollapse,
    GoInbox,
    BrowseHome,
    BrowseFolders,
    BrowseSpaces,
    BrowseThreads,
    FilterNetwork(Option<u8>),
    ScrollUp(ScrollStep),
    ScrollDown(ScrollStep),
    ScrollTop,
    ScrollBottom,
}

fn digit_number(digit: u8) -> KeyAction {
    KeyAction::FilterNetwork((digit != 0).then_some(digit))
}

fn plain_digit(c: char) -> Option<u8> {
    match c {
        '0'..='9' => Some(c as u8 - b'0'),
        _ => None,
    }
}

/// The characters macOS iTerm2 inserts with the default US layout when Option is held.
fn composed_digit(c: char) -> Option<u8> {
    match c {
        'º' => Some(0),
        '¡' => Some(1),
        '™' => Some(2),
        '£' => Some(3),
        '¢' => Some(4),
        '∞' => Some(5),
        '§' => Some(6),
        '¶' => Some(7),
        '•' => Some(8),
        'ª' => Some(9),
        _ => None,
    }
}

/// Turns one key event into an action. Release, repeat and unknown keys do nothing.
pub fn map(key: KeyEvent, context: KeyContext) -> KeyAction {
    map_with_text_input(key, context, context.text_input_focused())
}

fn map_with_text_input(key: KeyEvent, context: KeyContext, text_input: bool) -> KeyAction {
    if key.kind != KeyEventKind::Press {
        return KeyAction::None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        return KeyAction::Quit;
    }
    if key.modifiers.contains(KeyModifiers::ALT)
        && !key.modifiers.contains(KeyModifiers::CONTROL)
    {
        if let KeyCode::Char(c) = key.code {
            if let Some(digit) = plain_digit(c) {
                return digit_number(digit);
            }
        }
    }
    if !text_input && !key.modifiers.contains(KeyModifiers::CONTROL) {
        if let KeyCode::Char(c) = key.code {
            if let Some(digit) = plain_digit(c).or_else(|| composed_digit(c)) {
                return digit_number(digit);
            }
        }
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
            KeyCode::Char(' ') => KeyAction::ToggleCollapse,
            KeyCode::Char('i') => KeyAction::GoInbox,
            KeyCode::Char('n') => KeyAction::BrowseHome,
            KeyCode::Char('f') => KeyAction::BrowseFolders,
            KeyCode::Char('s') => KeyAction::BrowseSpaces,
            KeyCode::Char('t') => KeyAction::BrowseThreads,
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
            map(key(KeyCode::Esc, KeyModifiers::NONE), KeyContext::Inbox),
            KeyAction::Back
        );
        assert_eq!(
            map(key(KeyCode::PageUp, KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::ScrollUp(ScrollStep::Page)
        );
    }

    #[test]
    fn real_option_digits_filter_anywhere() {
        for context in [KeyContext::Inbox, KeyContext::Conversation] {
            for digit in 1..=9u8 {
                let mut event = key(
                    KeyCode::Char(char::from(b'0' + digit)),
                    KeyModifiers::ALT,
                );
                event.kind = KeyEventKind::Press;
                assert_eq!(map(event, context), KeyAction::FilterNetwork(Some(digit)));
            }
            assert_eq!(
                map(key(KeyCode::Char('0'), KeyModifiers::ALT), context),
                KeyAction::FilterNetwork(None)
            );
        }
    }

    #[test]
    fn composed_option_characters_filter_without_text_input() {
        let pairs = [
            ('¡', Some(1)),
            ('™', Some(2)),
            ('£', Some(3)),
            ('¢', Some(4)),
            ('∞', Some(5)),
            ('§', Some(6)),
            ('¶', Some(7)),
            ('•', Some(8)),
            ('ª', Some(9)),
            ('º', None),
        ];
        for context in [KeyContext::Inbox, KeyContext::Conversation] {
            for (c, expected) in pairs {
                assert_eq!(
                    map(key(KeyCode::Char(c), KeyModifiers::NONE), context),
                    KeyAction::FilterNetwork(expected),
                    "{c} in {context:?}"
                );
            }
            assert_eq!(
                map_with_text_input(
                    key(KeyCode::Char('¡'), KeyModifiers::NONE),
                    context,
                    true
                ),
                KeyAction::None
            );
            assert_eq!(
                map_with_text_input(
                    key(KeyCode::Char('1'), KeyModifiers::ALT),
                    context,
                    true
                ),
                KeyAction::FilterNetwork(Some(1))
            );
        }
    }

    #[test]
    fn plain_digits_filter_only_without_text_input() {
        for context in [KeyContext::Inbox, KeyContext::Conversation] {
            for (c, expected) in [('0', None), ('1', Some(1)), ('9', Some(9))] {
                assert_eq!(
                    map(key(KeyCode::Char(c), KeyModifiers::NONE), context),
                    KeyAction::FilterNetwork(expected)
                );
                assert_eq!(
                    map_with_text_input(key(KeyCode::Char(c), KeyModifiers::NONE), context, true),
                    KeyAction::None
                );
            }
        }
    }

    #[test]
    fn sidebar_browsing_keys_live_only_in_the_list() {
        for (code, action) in [
            (KeyCode::Char('n'), KeyAction::BrowseHome),
            (KeyCode::Char('f'), KeyAction::BrowseFolders),
            (KeyCode::Char('s'), KeyAction::BrowseSpaces),
            (KeyCode::Char('t'), KeyAction::BrowseThreads),
            (KeyCode::Char('i'), KeyAction::GoInbox),
            (KeyCode::Char(' '), KeyAction::ToggleCollapse),
        ] {
            assert_eq!(map(key(code, KeyModifiers::NONE), KeyContext::Inbox), action);
        }
        // In a conversation, `f` and space still page the message list.
        assert_eq!(
            map(key(KeyCode::Char('f'), KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::ScrollDown(ScrollStep::Page)
        );
        assert_eq!(
            map(key(KeyCode::Char(' '), KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::ScrollDown(ScrollStep::Page)
        );
    }

    #[test]
    fn control_digits_do_not_filter() {
        for context in [KeyContext::Inbox, KeyContext::Conversation] {
            assert_eq!(
                map(key(KeyCode::Char('1'), KeyModifiers::CONTROL), context),
                KeyAction::None
            );
        }
    }

    #[test]
    fn release_and_repeat_events_do_nothing() {
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            for (code, modifiers) in [
                (KeyCode::Char('q'), KeyModifiers::NONE),
                (KeyCode::Char('1'), KeyModifiers::ALT),
                (KeyCode::Char('¡'), KeyModifiers::NONE),
                (KeyCode::Esc, KeyModifiers::NONE),
                (KeyCode::Char('c'), KeyModifiers::CONTROL),
            ] {
                let mut event = key(code, modifiers);
                event.kind = kind;
                for context in [KeyContext::Inbox, KeyContext::Conversation] {
                    assert_eq!(map(event, context), KeyAction::None, "{kind:?} {code:?}");
                }
            }
        }
    }
}
