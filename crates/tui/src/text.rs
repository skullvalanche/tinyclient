//! Plain text to lines: measuring width and wrapping by grapheme cluster.
//!
//! Phase 1 draws messages as plain text, so the `:name:` text of a custom emoji is already the
//! right fallback. Phase 2 task A extends this module to turn message spans into styled runs and
//! block layouts; keep its public helpers (`wrap`, `display_width`, `truncate`) for the panes.

use protocol::Message;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Display columns a string takes in a terminal cell grid.
pub fn display_width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Cuts `text` to at most `width` columns, ending with an ellipsis when anything was cut.
/// Newlines become spaces so the result fits one row.
pub fn truncate(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0usize;
    let mut cut = false;
    for grapheme in text.graphemes(true) {
        let grapheme = match grapheme {
            "\n" | "\r" => " ",
            other => other,
        };
        let w = display_width(grapheme);
        if used + w > width {
            cut = true;
            break;
        }
        out.push_str(grapheme);
        used += w;
    }
    if cut {
        // Make room for the ellipsis by dropping whole graphemes from the end.
        while !out.is_empty() && display_width(&out) + 1 > width {
            if let Some((at, _)) = out.grapheme_indices(true).next_back() {
                out.truncate(at);
            } else {
                out.clear();
            }
        }
        out.push('…');
    }
    out
}

/// Wraps `text` to `width` columns, keeping explicit blank lines and never splitting a grapheme
/// cluster. Words break at whitespace where possible; a word wider than the line breaks at the
/// cell boundary.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    let mut out = Vec::new();
    for paragraph in normalized.split('\n') {
        if paragraph.trim().is_empty() {
            out.push(String::new());
            continue;
        }
        let mut line = String::new();
        let mut used = 0usize;
        let mut word = String::new();
        let mut word_w = 0usize;
        for grapheme in paragraph.graphemes(true) {
            if grapheme.chars().all(char::is_whitespace) {
                if !word.is_empty() {
                    place_word(&mut out, &mut line, &mut used, &word, word_w, width);
                    word.clear();
                    word_w = 0;
                }
            } else {
                word.push_str(grapheme);
                word_w += display_width(grapheme);
            }
        }
        if !word.is_empty() {
            place_word(&mut out, &mut line, &mut used, &word, word_w, width);
        }
        if !line.is_empty() {
            out.push(line);
        }
    }
    out
}

fn place_word(
    out: &mut Vec<String>,
    line: &mut String,
    used: &mut usize,
    word: &str,
    word_w: usize,
    width: usize,
) {
    if word_w <= width {
        if !line.is_empty() && *used + 1 + word_w > width {
            out.push(std::mem::take(line));
            *used = 0;
        }
        if !line.is_empty() {
            line.push(' ');
            *used += 1;
        }
        line.push_str(word);
        *used += word_w;
        return;
    }
    if !line.is_empty() {
        out.push(std::mem::take(line));
        *used = 0;
    }
    let mut chunk = String::new();
    let mut chunk_w = 0usize;
    for grapheme in word.graphemes(true) {
        let w = display_width(grapheme);
        if !chunk.is_empty() && chunk_w + w > width {
            out.push(std::mem::take(&mut chunk));
            chunk_w = 0;
        }
        if chunk.is_empty() && w > width {
            out.push(grapheme.to_owned());
            continue;
        }
        chunk.push_str(grapheme);
        chunk_w += w;
    }
    *line = chunk;
    *used = chunk_w;
}

/// The wrapped text of one message, oldest-first reading order. Phase 1 ignores span styles and
/// attachments; Phase 2 task A replaces the body with the rich layout from `rich.rs`.
pub fn message_lines(message: &Message, width: usize) -> Vec<Line<'static>> {
    if message.deleted {
        return vec![Line::from(Span::styled(
            "[deleted]",
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::ITALIC),
        ))];
    }
    if message.text.is_empty() {
        return Vec::new();
    }
    wrap(&message.text, width)
        .into_iter()
        .map(|line| Line::from(Span::raw(line)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_counts_columns_not_bytes() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width("héllo"), 5);
        assert_eq!(display_width("👍"), 2);
        assert_eq!(display_width("👩‍👩‍👦"), 2);
    }

    #[test]
    fn wrapping_keeps_words_and_emoji_together() {
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("a\n\nb", 10), vec!["a", "", "b"]);
        let lines = wrap("hi 👩‍👩‍👦 there", 9);
        assert_eq!(lines, vec!["hi 👩‍👩‍👦", "there"]);
        assert!(lines.iter().all(|line| display_width(line) <= 9));
    }

    #[test]
    fn a_long_word_breaks_at_the_cell_boundary() {
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(wrap("👩‍👩‍👦👩‍👩‍👦", 2), vec!["👩‍👩‍👦", "👩‍👩‍👦"]);
    }

    #[test]
    fn truncation_respects_width() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
        assert_eq!(truncate("a\nb", 5), "a b");
        assert!(truncate("👩‍👩‍👦👩‍👩‍👦", 3) == "👩‍👩‍👦…");
    }

    #[test]
    fn custom_emoji_keeps_its_text_fallback_and_deleted_gets_a_tombstone() {
        let mut message = Message::plain("1", "Ada", "hi :wave: there", 1, false);
        let lines = message_lines(&message, 40);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].to_string(), "hi :wave: there");
        message.deleted = true;
        assert_eq!(message_lines(&message, 40)[0].to_string(), "[deleted]");
    }
}
