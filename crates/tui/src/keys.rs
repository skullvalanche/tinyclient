//! The key map. Phase 1 navigates the inbox and reads one conversation, with Option+number
//! filtering the inbox by network; Phase 2 tasks add their keys here and handle the new
//! `KeyAction` variants in `app.rs`.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// Which pane has the keys now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyContext {
    Inbox,
    Conversation,
    Composer,
    Picker,
}

impl KeyContext {
    /// Whether a text field owns the keyboard.
    pub fn text_input_focused(self) -> bool {
        match self {
            KeyContext::Inbox | KeyContext::Conversation => false,
            KeyContext::Composer | KeyContext::Picker => true,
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
pub enum ComposerAction {
    Insert(char),
    Newline,
    Send,
    Cancel,
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
    SelectLeft,
    SelectRight,
    SelectUp,
    SelectDown,
    SelectWordLeft,
    SelectWordRight,
    SelectLineStart,
    SelectLineEnd,
    SelectDocStart,
    SelectDocEnd,
    Backspace,
    Delete,
    DeleteWordLeft,
    DeleteWordRight,
    DeleteLineStart,
    Undo,
    Redo,
    SelectAll,
    CompleteAccept,
    CompletePrev,
    AttachPath,
    RemoveAttachment,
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
    BrowseChannels,
    JoinChannel,
    FilterNetwork(Option<u8>),
    ToggleInboxFilter,
    ScrollUp(ScrollStep),
    ScrollDown(ScrollStep),
    ScrollTop,
    ScrollBottom,
    FocusComposer,
    Composer(ComposerAction),
    SelectMessagePrev,
    SelectMessageNext,
    Reply,
    EditSelected,
    DeleteSelected,
    RetryFailed,
    OpenReactions,
    ToggleSpoilers,
    OpenPalette,
    OpenComposerPicker,
    OpenThread,
    SwitchPane,
    OpenLinkOrFile,
    ChannelMute,
    ChannelStar,
    ChannelMarkRead,
    ChannelLeave,
    AttachFile,
    Help,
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
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('k') {
        return KeyAction::OpenPalette;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('o') {
        return KeyAction::OpenComposerPicker;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('t') {
        return KeyAction::SwitchPane;
    }
    if context == KeyContext::Composer {
        return map_composer(key);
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
            KeyCode::Char(':') if !text_input => KeyAction::OpenPalette,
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
            KeyCode::Char('u') => KeyAction::ToggleInboxFilter,
            KeyCode::Char('n') => KeyAction::BrowseHome,
            KeyCode::Char('f') => KeyAction::BrowseFolders,
            KeyCode::Char('s') => KeyAction::BrowseSpaces,
            KeyCode::Char('t') => KeyAction::BrowseThreads,
            KeyCode::Char('b') => KeyAction::BrowseChannels,
            KeyCode::Char('m') => KeyAction::ChannelMute,
            KeyCode::Char('*') => KeyAction::ChannelStar,
            KeyCode::Char('M') => KeyAction::ChannelMarkRead,
            KeyCode::Char('L') => KeyAction::ChannelLeave,
            KeyCode::Char('?') => KeyAction::Help,
            KeyCode::Esc | KeyCode::Char('h') | KeyCode::Left | KeyCode::Backspace => KeyAction::Back,
            _ => KeyAction::None,
        },
        KeyContext::Conversation => match key.code {
            KeyCode::Char(':') if !text_input => KeyAction::OpenPalette,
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
            KeyCode::Enter | KeyCode::Char('i') => KeyAction::FocusComposer,
            KeyCode::Char('[') => KeyAction::SelectMessagePrev,
            KeyCode::Char(']') => KeyAction::SelectMessageNext,
            KeyCode::Char('R') => KeyAction::Reply,
            KeyCode::Char('e') => KeyAction::EditSelected,
            KeyCode::Char('x') => KeyAction::DeleteSelected,
            KeyCode::Char('t') => KeyAction::RetryFailed,
            KeyCode::Char('+') | KeyCode::Char('=') => KeyAction::OpenReactions,
            KeyCode::Char('s') => KeyAction::ToggleSpoilers,
            KeyCode::Char('T') => KeyAction::OpenThread,
            KeyCode::Char('J') => KeyAction::JoinChannel,
            KeyCode::Char('o') => KeyAction::OpenLinkOrFile,
            KeyCode::Char('m') => KeyAction::ChannelMute,
            KeyCode::Char('*') => KeyAction::ChannelStar,
            KeyCode::Char('M') => KeyAction::ChannelMarkRead,
            KeyCode::Char('L') => KeyAction::ChannelLeave,
            KeyCode::Char('a') => KeyAction::AttachFile,
            KeyCode::Char('?') => KeyAction::Help,
            _ => KeyAction::None,
        },
        KeyContext::Composer => map_composer(key),
        KeyContext::Picker => KeyAction::None,
    }
}

/// Keys inside the focused composer. Every printable character, including digits and the
/// Option-composed characters used for inbox filtering elsewhere, is text here and never a
/// command. Only Ctrl+C keeps its global meaning.
fn map_composer(key: KeyEvent) -> KeyAction {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    if ctrl {
        return match key.code {
            KeyCode::Char('a') if shift => KeyAction::Composer(ComposerAction::SelectAll),
            KeyCode::Char('a') => KeyAction::Composer(ComposerAction::LineStart),
            KeyCode::Char('e') => KeyAction::Composer(ComposerAction::LineEnd),
            KeyCode::Char('u') => KeyAction::Composer(ComposerAction::DeleteLineStart),
            KeyCode::Char('w') | KeyCode::Backspace => {
                KeyAction::Composer(ComposerAction::DeleteWordLeft)
            }
            KeyCode::Char('d') | KeyCode::Delete => KeyAction::Composer(ComposerAction::Delete),
            KeyCode::Char('b') => KeyAction::Composer(ComposerAction::Left),
            KeyCode::Char('f') => KeyAction::Composer(ComposerAction::Right),
            KeyCode::Char('h') => KeyAction::Composer(ComposerAction::Backspace),
            KeyCode::Char('z') if shift => KeyAction::Composer(ComposerAction::Redo),
            KeyCode::Char('z') => KeyAction::Composer(ComposerAction::Undo),
            KeyCode::Char('y') => KeyAction::Composer(ComposerAction::Redo),
            KeyCode::Char('g') => KeyAction::Composer(ComposerAction::AttachPath),
            KeyCode::Char('x') => KeyAction::Composer(ComposerAction::RemoveAttachment),
            KeyCode::Enter => KeyAction::Composer(ComposerAction::Newline),
            KeyCode::Home if shift => KeyAction::Composer(ComposerAction::SelectDocStart),
            KeyCode::Home => KeyAction::Composer(ComposerAction::DocStart),
            KeyCode::End if shift => KeyAction::Composer(ComposerAction::SelectDocEnd),
            KeyCode::End => KeyAction::Composer(ComposerAction::DocEnd),
            _ => KeyAction::None,
        };
    }
    if alt {
        match key.code {
            KeyCode::Enter => return KeyAction::Composer(ComposerAction::Newline),
            KeyCode::Backspace => return KeyAction::Composer(ComposerAction::DeleteWordLeft),
            KeyCode::Delete => return KeyAction::Composer(ComposerAction::DeleteWordRight),
            KeyCode::Left if shift => return KeyAction::Composer(ComposerAction::SelectWordLeft),
            KeyCode::Left => return KeyAction::Composer(ComposerAction::WordLeft),
            KeyCode::Right if shift => return KeyAction::Composer(ComposerAction::SelectWordRight),
            KeyCode::Right => return KeyAction::Composer(ComposerAction::WordRight),
            KeyCode::Char(c) if !c.is_control() => {
                return KeyAction::Composer(ComposerAction::Insert(c));
            }
            _ => {}
        }
    }
    match key.code {
        KeyCode::Enter if shift => KeyAction::Composer(ComposerAction::Newline),
        KeyCode::Enter => KeyAction::Composer(ComposerAction::Send),
        KeyCode::Esc => KeyAction::Composer(ComposerAction::Cancel),
        KeyCode::Tab => KeyAction::Composer(ComposerAction::CompleteAccept),
        KeyCode::BackTab => KeyAction::Composer(ComposerAction::CompletePrev),
        KeyCode::Backspace => KeyAction::Composer(ComposerAction::Backspace),
        KeyCode::Delete => KeyAction::Composer(ComposerAction::Delete),
        KeyCode::Left if shift => KeyAction::Composer(ComposerAction::SelectLeft),
        KeyCode::Left => KeyAction::Composer(ComposerAction::Left),
        KeyCode::Right if shift => KeyAction::Composer(ComposerAction::SelectRight),
        KeyCode::Right => KeyAction::Composer(ComposerAction::Right),
        KeyCode::Up if shift => KeyAction::Composer(ComposerAction::SelectUp),
        KeyCode::Up => KeyAction::Composer(ComposerAction::Up),
        KeyCode::Down if shift => KeyAction::Composer(ComposerAction::SelectDown),
        KeyCode::Down => KeyAction::Composer(ComposerAction::Down),
        KeyCode::Home if ctrl && shift => KeyAction::Composer(ComposerAction::SelectDocStart),
        KeyCode::Home if ctrl => KeyAction::Composer(ComposerAction::DocStart),
        KeyCode::Home if shift => KeyAction::Composer(ComposerAction::SelectLineStart),
        KeyCode::Home => KeyAction::Composer(ComposerAction::LineStart),
        KeyCode::End if ctrl && shift => KeyAction::Composer(ComposerAction::SelectDocEnd),
        KeyCode::End if ctrl => KeyAction::Composer(ComposerAction::DocEnd),
        KeyCode::End if shift => KeyAction::Composer(ComposerAction::SelectLineEnd),
        KeyCode::End => KeyAction::Composer(ComposerAction::LineEnd),
        KeyCode::Char(c) if !ctrl => KeyAction::Composer(ComposerAction::Insert(c)),
        _ => KeyAction::None,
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
    fn colon_opens_the_command_palette_except_where_it_is_text() {
        let colon = key(KeyCode::Char(':'), KeyModifiers::SHIFT);
        for context in [KeyContext::Inbox, KeyContext::Conversation] {
            assert_eq!(map(colon, context), KeyAction::OpenPalette);
            assert_eq!(map_with_text_input(colon, context, true), KeyAction::None);
        }
        assert_ne!(map(colon, KeyContext::Composer), KeyAction::OpenPalette);
    }

    #[test]
    fn control_k_opens_the_command_palette_in_both_panes() {
        for context in [KeyContext::Inbox, KeyContext::Conversation] {
            assert_eq!(
                map(key(KeyCode::Char('k'), KeyModifiers::CONTROL), context),
                KeyAction::OpenPalette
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
        assert_eq!(
            map(key(KeyCode::Char('s'), KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::ToggleSpoilers
        );
        assert_eq!(
            map(key(KeyCode::Char('x'), KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::DeleteSelected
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
    fn composer_types_digits_composed_chars_q_j_and_option_digits() {
        for ch in [
            '0', '1', '9', 'q', 'j', '¡', '™', '£', '¢', '∞', '§', '¶', '•', 'ª', 'º',
        ] {
            assert_eq!(
                map(key(KeyCode::Char(ch), KeyModifiers::NONE), KeyContext::Composer),
                KeyAction::Composer(ComposerAction::Insert(ch)),
                "{ch}"
            );
        }
        assert_eq!(
            map(key(KeyCode::Char('1'), KeyModifiers::ALT), KeyContext::Composer),
            KeyAction::Composer(ComposerAction::Insert('1'))
        );
        assert_eq!(
            map(key(KeyCode::Char('c'), KeyModifiers::CONTROL), KeyContext::Composer),
            KeyAction::Quit
        );
    }

    #[test]
    fn composer_enter_sends_and_shift_or_option_enter_adds_a_line() {
        assert_eq!(
            map(key(KeyCode::Enter, KeyModifiers::NONE), KeyContext::Composer),
            KeyAction::Composer(ComposerAction::Send)
        );
        assert_eq!(
            map(key(KeyCode::Enter, KeyModifiers::SHIFT), KeyContext::Composer),
            KeyAction::Composer(ComposerAction::Newline)
        );
        assert_eq!(
            map(key(KeyCode::Enter, KeyModifiers::ALT), KeyContext::Composer),
            KeyAction::Composer(ComposerAction::Newline)
        );
        assert_eq!(
            map(key(KeyCode::Esc, KeyModifiers::NONE), KeyContext::Composer),
            KeyAction::Composer(ComposerAction::Cancel)
        );
        assert_eq!(
            map(key(KeyCode::Char('q'), KeyModifiers::NONE), KeyContext::Composer),
            KeyAction::Composer(ComposerAction::Insert('q'))
        );
    }

    #[test]
    fn message_selection_and_reaction_keys() {
        assert_eq!(
            map(key(KeyCode::Char('['), KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::SelectMessagePrev
        );
        assert_eq!(
            map(key(KeyCode::Char(']'), KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::SelectMessageNext
        );
        assert_eq!(
            map(key(KeyCode::Char('+'), KeyModifiers::SHIFT), KeyContext::Conversation),
            KeyAction::OpenReactions
        );
        assert_eq!(
            map(key(KeyCode::Enter, KeyModifiers::NONE), KeyContext::Picker),
            KeyAction::None
        );
    }

    #[test]
    fn o_opens_a_messages_link_or_file_in_a_conversation() {
        assert_eq!(
            map(key(KeyCode::Char('o'), KeyModifiers::NONE), KeyContext::Conversation),
            KeyAction::OpenLinkOrFile
        );
        assert_eq!(
            map(key(KeyCode::Char('o'), KeyModifiers::NONE), KeyContext::Inbox),
            KeyAction::None
        );
    }

    #[test]
    fn thread_keys_open_and_switch_pane() {
        assert_eq!(
            map(key(KeyCode::Char('T'), KeyModifiers::SHIFT), KeyContext::Conversation),
            KeyAction::OpenThread
        );
        for context in [
            KeyContext::Inbox,
            KeyContext::Conversation,
            KeyContext::Composer,
        ] {
            assert_eq!(
                map(key(KeyCode::Char('t'), KeyModifiers::CONTROL), context),
                KeyAction::SwitchPane,
                "{context:?}"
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
