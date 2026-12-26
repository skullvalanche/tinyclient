//! Text to lines: measuring width, wrapping by grapheme cluster, and turning a message's text and
//! spans into styled terminal lines with block layout.
//!
//! The span and block model is copied from `crates/tinyclient/src/gui/conversation/rich.rs` (by
//! way of `rich.rs`'s header), keeping the same rules: spans may nest and overlap, block spans
//! cover whole lines and are drawn outside inline spans, code spans and mentions get one-cell
//! padding, and spoilers stay covered until revealed. The terminal-specific part is the wrapping
//! and style mapping: bold, italic, underline, strike, code, code blocks, quotes, lists, headings,
//! small subtext, links, mentions, timestamps and custom emoji. Custom emoji are kept as
//! `:name:` text until `emoji_ready` says their image is ready, when they become one two-cell
//! [`EmojiSlot`] for the pane to paint over.

use protocol::{MediaFile, MentionKind, Message, Span, Style};
use ratatui::style::{Color, Modifier, Style as TuiStyle};
use ratatui::text::{Line, Span as TuiSpan};
use std::borrow::Cow;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The cells a custom emoji image occupies.
pub const EMOJI_COLS: usize = 2;
/// Padding inside inline code and mentions, the same character `rich.rs` uses.
const PAD: &str = "\u{2005}";
const CODE_BG: Color = Color::Rgb(34, 38, 46);
const CODE_FG: Color = Color::Rgb(220, 225, 235);
const BOX_BG: Color = Color::Rgb(46, 52, 62);
const HIDDEN: Color = Color::DarkGray;
const MONTHS_LONG: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September",
    "October", "November", "December",
];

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
#[allow(dead_code)]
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

#[allow(dead_code)]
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

// ---------------------------------------------------------------------------------------------
// Blocks and inline runs, copied and trimmed from gui/conversation/rich.rs.

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(Inline),
    Heading { level: u8, text: Inline },
    Small(Inline),
    Quote(Inline),
    Item { ordered: bool, depth: u8, number: u32, text: Inline },
    Code { language: String, text: String },
}

/// Styled text. `runs` cover `text` end to end.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Inline {
    pub text: String,
    pub runs: Vec<Run>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Run {
    /// Bytes of [`Inline::text`].
    pub len: usize,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<String>,
    pub action: bool,
    pub mention: Option<MentionKind>,
    /// Which spoiler this is part of: the span's start, which names it within the message.
    pub spoiler: Option<u32>,
    /// A custom emoji. The text stays `:name:` until its image is ready.
    pub emoji: Option<MediaFile>,
    /// A live timestamp chip (`Style::Time`).
    pub time: bool,
    /// "(edited)", after the last word.
    pub mark: bool,
}

impl Run {
    fn same_style(&self, other: &Run) -> bool {
        Run { len: 0, ..self.clone() } == Run { len: 0, ..other.clone() }
    }

    /// Drawn on a background that the padding belongs to.
    fn boxed(&self) -> bool {
        self.code || self.mention.is_some() || self.time
    }

    fn same_box(&self, other: &Run) -> bool {
        self.code == other.code && self.mention == other.mention && self.time == other.time
    }
}

impl Inline {
    /// The byte range of each run, in order.
    pub fn ranges(&self) -> impl Iterator<Item = (Range<usize>, &Run)> {
        self.runs.iter().scan(0, |at, run| {
            let range = *at..*at + run.len;
            *at = range.end;
            Some((range, run))
        })
    }
}

/// The nearest character boundary at or before `at`, so a span that is off by a byte cannot
/// split a character.
fn floor(text: &str, at: u32) -> usize {
    let mut at = (at as usize).min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn is_block(style: &Style) -> bool {
    matches!(
        style,
        Style::CodeBlock { .. }
            | Style::Quote
            | Style::ListItem { .. }
            | Style::Heading { .. }
            | Style::Small
    )
}

fn block_rank(style: &Style) -> u8 {
    match style {
        Style::CodeBlock { .. } => 0,
        Style::Quote => 1,
        Style::ListItem { .. } => 2,
        Style::Heading { .. } => 3,
        Style::Small => 4,
        _ => 5,
    }
}

fn timestamp_words(unix: i64, form: char, now: i64) -> String {
    let t = crate::time::local(unix);
    let month = MONTHS_LONG[t.month % 12];
    match form {
        't' => crate::time::clock(unix),
        'T' => crate::time::clock(unix),
        'd' => format!("{:02}/{:02}/{}", t.month + 1, t.day, t.year),
        'D' => format!("{month} {}, {}", t.day, t.year),
        'R' => {
            let diff = now - unix;
            let plural = |n: i64, one: &str| {
                if n == 1 {
                    format!("1 {one}")
                } else {
                    format!("{n} {one}s")
                }
            };
            if diff.abs() < 60 {
                "now".to_owned()
            } else if diff > 0 {
                let d = diff;
                if d < 3600 {
                    format!("{} ago", plural(d / 60, "minute"))
                } else if d < 86_400 {
                    format!("{} ago", plural(d / 3600, "hour"))
                } else {
                    format!("{} ago", plural(d / 86_400, "day"))
                }
            } else {
                let d = -diff;
                if d < 3600 {
                    format!("in {}", plural(d / 60, "minute"))
                } else if d < 86_400 {
                    format!("in {}", plural(d / 3600, "hour"))
                } else {
                    format!("in {}", plural(d / 86_400, "day"))
                }
            }
        }
        _ => format!("{month} {}, {} {}", t.day, t.year, crate::time::clock(unix)),
    }
}

/// The styled runs of `text[range]`.
fn inline(text: &str, spans: &[Span], range: Range<usize>, now: i64) -> Inline {
    let within = |span: &&Span| {
        !is_block(&span.style)
            && floor(text, span.start) < range.end
            && floor(text, span.end) > range.start
    };
    let spans: Vec<&Span> = spans.iter().filter(within).collect();
    let mut cuts = vec![range.start, range.end];
    for span in &spans {
        cuts.push(floor(text, span.start).clamp(range.start, range.end));
        cuts.push(floor(text, span.end).clamp(range.start, range.end));
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut pieces: Vec<(String, Run)> = Vec::new();
    for cut in cuts.windows(2) {
        let (start, end) = (cut[0], cut[1]);
        let mut run = Run::default();
        let mut shown: Cow<'_, str> = Cow::Borrowed(&text[start..end]);
        for span in spans
            .iter()
            .filter(|span| floor(text, span.start) <= start && floor(text, span.end) >= end)
        {
            match &span.style {
                Style::Bold => run.bold = true,
                Style::Italic => run.italic = true,
                Style::Underline => run.underline = true,
                Style::Strike => run.strike = true,
                Style::Code => run.code = true,
                Style::Spoiler => run.spoiler = Some(span.start),
                Style::Link { url } => run.link = Some(url.clone()),
                Style::Hashtag | Style::Command | Style::Username { .. } | Style::Copyable => {
                    run.action = true
                }
                Style::Mention { kind, .. } => run.mention = Some(*kind),
                Style::Emoji { file } => {
                    // Keep the text as written (`:name:`) until the image is ready.
                    run.emoji = Some(file.clone());
                }
                Style::Time { unix, form } => {
                    run.time = true;
                    if start == floor(text, span.start).max(range.start) {
                        shown = Cow::Owned(timestamp_words(*unix, *form, now));
                    } else {
                        shown = Cow::Borrowed("");
                    }
                }
                Style::CodeBlock { .. }
                | Style::Quote
                | Style::ListItem { .. }
                | Style::Heading { .. }
                | Style::Small => {}
            }
        }
        if run.time && shown.is_empty() {
            continue;
        }
        match pieces.last_mut() {
            Some((before, last))
                if last.same_style(&run) && run.emoji.is_none() && !run.time =>
            {
                before.push_str(&shown);
            }
            _ => pieces.push((shown.into_owned(), run)),
        }
    }

    let mut out = Inline::default();
    for (ix, (shown, run)) in pieces.iter().enumerate() {
        let opens = run.boxed() && !ix.checked_sub(1).is_some_and(|ix| pieces[ix].1.same_box(run));
        let closes =
            run.boxed() && !pieces.get(ix + 1).is_some_and(|(_, next)| next.same_box(run));
        let before = if opens { PAD } else { "" };
        let after = if closes { PAD } else { "" };
        out.text.extend([before, shown.as_str(), after]);
        out.runs.push(Run { len: before.len() + shown.len() + after.len(), ..run.clone() });
    }
    out
}

/// Blank lines at either end of a paragraph belong to the blocks around it.
fn trimmed(text: &str, range: Range<usize>) -> Range<usize> {
    let slice = &text[range.clone()];
    let start = range.start + (slice.len() - slice.trim_start_matches(['\n', '\r']).len());
    let end = range.end - (slice.len() - slice.trim_end_matches(['\n', '\r', ' ']).len());
    start..end.max(start)
}

/// The blocks of `text` with `spans` applied, top to bottom.
pub fn blocks_at(text: &str, spans: &[Span], now: i64) -> Vec<Block> {
    let mut whole: Vec<&Span> = spans.iter().filter(|span| is_block(&span.style)).collect();
    whole.sort_by_key(|span| (span.start, block_rank(&span.style)));

    let mut out = Vec::new();
    let mut at = 0;
    // The number the next ordered item gets, per depth.
    let mut numbers = [0u32; 3];
    let paragraph = |out: &mut Vec<Block>, range: Range<usize>| {
        let range = trimmed(text, range);
        if !range.is_empty() {
            out.push(Block::Text(inline(text, spans, range, now)));
        }
    };
    for span in whole {
        let (start, end) = (floor(text, span.start), floor(text, span.end));
        // A block inside another (a quote in a quote) is already drawn by the outer one.
        if start < at || end <= start {
            continue;
        }
        if !trimmed(text, at..start).is_empty() {
            numbers = [0; 3];
        }
        paragraph(&mut out, at..start);
        let body = trimmed(text, start..end);
        match &span.style {
            Style::CodeBlock { language } => {
                numbers = [0; 3];
                let code = text[start..end].trim_matches(['\n', '\r']);
                out.push(Block::Code { language: language.clone(), text: code.to_owned() });
            }
            Style::Quote => {
                numbers = [0; 3];
                // Consecutive quoted lines are one quote under one bar.
                let more = inline(text, spans, body, now);
                match out.last_mut() {
                    Some(Block::Quote(quote)) => {
                        quote.text.push('\n');
                        quote.runs.push(Run { len: 1, ..Run::default() });
                        quote.text.push_str(&more.text);
                        quote.runs.extend(more.runs);
                    }
                    _ => out.push(Block::Quote(more)),
                }
            }
            Style::ListItem { ordered, depth } => {
                // Three levels are drawn; deeper ones sit on the third.
                let depth = (*depth).min(2);
                numbers[depth as usize] += 1;
                for deeper in &mut numbers[depth as usize + 1..] {
                    *deeper = 0;
                }
                out.push(Block::Item {
                    ordered: *ordered,
                    depth,
                    number: numbers[depth as usize],
                    text: inline(text, spans, body, now),
                });
            }
            Style::Heading { level } => {
                numbers = [0; 3];
                out.push(Block::Heading {
                    level: (*level).clamp(1, 3),
                    text: inline(text, spans, body, now),
                });
            }
            Style::Small => {
                numbers = [0; 3];
                out.push(Block::Small(inline(text, spans, body, now)));
            }
            _ => {}
        }
        at = end;
    }
    paragraph(&mut out, at..text.len());
    out
}

// ---------------------------------------------------------------------------------------------
// Terminal layout.

/// A custom emoji drawn as an image in one line, at `col` columns from the body's left edge.
#[derive(Debug, Clone, PartialEq)]
pub struct EmojiSlot {
    pub col: usize,
    pub file: MediaFile,
}

/// A link run on one laid-out line, in display columns, for mouse hit-testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineLink {
    pub start: usize,
    pub end: usize,
    pub url: String,
    /// The link's visible words, kept whole across wrapping for the masked-link guard.
    pub label: String,
}

/// One terminal line of a message body and the custom emoji images sitting on it.
#[derive(Debug, Clone, Default)]
pub struct BodyLine {
    pub line: Line<'static>,
    pub emojis: Vec<EmojiSlot>,
    /// Every custom emoji named on this line, whether or not its image is ready yet, so media
    /// fetching can ask for what is on screen while the `:name:` fallback is still drawn.
    pub emoji_files: Vec<MediaFile>,
    /// Clickable link ranges on this line, hidden spoilers excluded.
    pub links: Vec<LineLink>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkMeta {
    url: String,
    label: String,
}

#[derive(Debug, Clone)]
struct Atom {
    text: String,
    width: usize,
    style: TuiStyle,
    emoji: Option<MediaFile>,
    hint: Option<MediaFile>,
    link: Option<LinkMeta>,
    space: bool,
    newline: bool,
}

#[derive(Debug, Clone)]
struct LineAtom {
    text: String,
    width: usize,
    style: TuiStyle,
    emoji: Option<MediaFile>,
    hint: Option<MediaFile>,
    link: Option<LinkMeta>,
}

fn hidden_style() -> TuiStyle {
    TuiStyle::default().fg(HIDDEN).bg(HIDDEN)
}

/// Whether display column `col` of a laid-out line is a covered spoiler.
pub fn hidden_spoiler_at(line: &Line, col: usize) -> bool {
    let hidden = hidden_style();
    let mut used = 0usize;
    for span in &line.spans {
        let width = display_width(&span.content);
        if col >= used && col < used + width {
            return span.style.fg == hidden.fg && span.style.bg == hidden.bg;
        }
        used += width;
    }
    false
}

fn run_style(run: &Run, base: TuiStyle, show_spoilers: bool) -> TuiStyle {
    let mut style = base;
    if run.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if run.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if run.underline {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if run.strike {
        style = style.add_modifier(Modifier::CROSSED_OUT);
    }
    if run.code {
        style = style.fg(Color::LightYellow).bg(CODE_BG);
    }
    if run.link.is_some() || run.action {
        style = style.fg(Color::Cyan).add_modifier(Modifier::UNDERLINED);
    }
    if let Some(kind) = run.mention {
        let color = match kind {
            MentionKind::Everyone | MentionKind::Role => Color::LightRed,
            _ => Color::LightBlue,
        };
        style = style.fg(color).bg(BOX_BG).add_modifier(Modifier::BOLD);
    }
    if run.time {
        style = style.fg(Color::Cyan).bg(CODE_BG);
    }
    if run.mark {
        style = style.fg(Color::DarkGray).add_modifier(Modifier::ITALIC);
    }
    if run.spoiler.is_some() {
        if show_spoilers {
            style = style.bg(CODE_BG);
        } else {
            // Hidden text is a solid cover so nothing shows through.
            style = hidden_style();
        }
    }
    style
}

fn inline_link_label(inline: &Inline, url: &str) -> String {
    let words: String = inline
        .ranges()
        .filter(|(_, run)| run.link.as_deref() == Some(url))
        .map(|(range, _)| &inline.text[range])
        .collect();
    let trimmed = words.trim();
    if trimmed.is_empty() {
        url.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn inline_atoms(
    inline: &Inline,
    base: TuiStyle,
    show_spoilers: bool,
    emoji_ready: &dyn Fn(&MediaFile) -> bool,
) -> Vec<Atom> {
    let mut atoms = Vec::new();
    for (range, run) in inline.ranges() {
        let Some(text) = inline.text.get(range) else { continue };
        let hidden = run.spoiler.is_some() && !show_spoilers;
        let style = run_style(run, base, show_spoilers);
        let link = if hidden {
            None
        } else {
            run.link.as_ref().map(|url| LinkMeta {
                url: url.clone(),
                label: inline_link_label(inline, url),
            })
        };
        if let Some(file) = &run.emoji {
            if emoji_ready(file) {
                if hidden {
                    atoms.push(Atom {
                        text: "█".repeat(EMOJI_COLS),
                        width: EMOJI_COLS,
                        style: hidden_style(),
                        emoji: None,
                        hint: None,
                        link: None,
                        space: false,
                        newline: false,
                    });
                } else {
                    atoms.push(Atom {
                        text: " ".repeat(EMOJI_COLS),
                        width: EMOJI_COLS,
                        style,
                        emoji: Some(file.clone()),
                        hint: None,
                        link: None,
                        space: false,
                        newline: false,
                    });
                }
                continue;
            }
        }
        for grapheme in text.graphemes(true) {
            if grapheme == "\n" {
                atoms.push(Atom {
                    text: String::new(),
                    width: 0,
                    style,
                    emoji: None,
                    hint: None,
                    link: None,
                    space: false,
                    newline: true,
                });
                continue;
            }
            if grapheme == "\r" {
                continue;
            }
            if grapheme == "\t" {
                atoms.push(Atom {
                    text: "    ".to_owned(),
                    width: 4,
                    style,
                    emoji: None,
                    hint: None,
                    link: link.clone(),
                    space: true,
                    newline: false,
                });
                continue;
            }
            let width = display_width(grapheme);
            if hidden {
                if grapheme.chars().all(char::is_whitespace) {
                    atoms.push(Atom {
                        text: " ".to_owned(),
                        width: width.max(1),
                        style: hidden_style(),
                        emoji: None,
                        hint: None,
                        link: None,
                        space: true,
                        newline: false,
                    });
                } else {
                    let cells = width.max(1);
                    atoms.push(Atom {
                        text: "█".repeat(cells),
                        width: cells,
                        style: hidden_style(),
                        emoji: None,
                        hint: None,
                        link: None,
                        space: false,
                        newline: false,
                    });
                }
                continue;
            }
            let space = grapheme == " ";
            atoms.push(Atom {
                text: grapheme.to_owned(),
                width,
                style,
                emoji: None,
                hint: if hidden { None } else { run.emoji.clone() },
                link: link.clone(),
                space,
                newline: false,
            });
        }
    }
    atoms
}

fn push_atom(line: &mut Vec<LineAtom>, atom: &Atom) {
    if let Some(last) = line.last_mut() {
        // Merge adjacent plain text atoms of one style to keep spans small.
        if last.emoji.is_none()
            && atom.emoji.is_none()
            && last.hint.is_none()
            && atom.hint.is_none()
            && last.link == atom.link
            && last.style == atom.style
        {
            last.text.push_str(&atom.text);
            last.width += atom.width;
            return;
        }
    }
    line.push(LineAtom {
        text: atom.text.clone(),
        width: atom.width,
        style: atom.style,
        emoji: atom.emoji.clone(),
        hint: atom.hint.clone(),
        link: atom.link.clone(),
    });
}

fn push_file(files: &mut Vec<MediaFile>, file: &MediaFile) {
    if !files.iter().any(|known| known.id == file.id) {
        files.push(file.clone());
    }
}

fn finish_line(atoms: &[LineAtom]) -> BodyLine {
    let mut spans: Vec<TuiSpan<'static>> = Vec::new();
    let mut emojis = Vec::new();
    let mut emoji_files = Vec::new();
    let mut links: Vec<LineLink> = Vec::new();
    let mut col = 0usize;
    for atom in atoms {
        if let Some(meta) = &atom.link {
            if atom.width > 0 {
                if let Some(last) = links.last_mut() {
                    if last.end == col && last.url == meta.url && last.label == meta.label {
                        last.end += atom.width;
                    } else {
                        links.push(LineLink {
                            start: col,
                            end: col + atom.width,
                            url: meta.url.clone(),
                            label: meta.label.clone(),
                        });
                    }
                } else {
                    links.push(LineLink {
                        start: col,
                        end: col + atom.width,
                        url: meta.url.clone(),
                        label: meta.label.clone(),
                    });
                }
            }
        }
        if let Some(file) = &atom.emoji {
            spans.push(TuiSpan::styled(atom.text.clone(), atom.style));
            emojis.push(EmojiSlot { col, file: file.clone() });
            push_file(&mut emoji_files, file);
        } else {
            if let Some(hint) = &atom.hint {
                push_file(&mut emoji_files, hint);
            }
            if let Some(last) = spans.last_mut() {
                if last.style == atom.style && atom.hint.is_none() && atom.emoji.is_none() {
                    let mut merged = last.content.to_string();
                    merged.push_str(&atom.text);
                    last.content = Cow::Owned(merged);
                } else {
                    spans.push(TuiSpan::styled(atom.text.clone(), atom.style));
                }
            } else {
                spans.push(TuiSpan::styled(atom.text.clone(), atom.style));
            }
        }
        col += atom.width;
    }
    BodyLine { line: Line::from(spans), emojis, emoji_files, links }
}

fn wrap_atoms(atoms: &[Atom], width: usize, base: TuiStyle) -> Vec<BodyLine> {
    if width == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    for end in 0..=atoms.len() {
        let at_break = end == atoms.len() || atoms[end].newline;
        if !at_break {
            continue;
        }
        let paragraph = &atoms[start..end];
        start = end + 1;
        // Split into words, remembering the style and link of the whitespace before each word.
        let mut words: Vec<(Vec<&Atom>, usize, TuiStyle, Option<LinkMeta>)> = Vec::new();
        let mut current: Vec<&Atom> = Vec::new();
        let mut current_w = 0usize;
        let mut sep_style = base;
        let mut sep_link: Option<LinkMeta> = None;
        for atom in paragraph {
            if atom.space {
                if !current.is_empty() {
                    words.push((std::mem::take(&mut current), current_w, sep_style, sep_link.clone()));
                    current_w = 0;
                    sep_style = atom.style;
                    sep_link = atom.link.clone();
                } else {
                    sep_style = atom.style;
                    sep_link = atom.link.clone();
                }
            } else {
                current.push(atom);
                current_w += atom.width;
            }
        }
        if !current.is_empty() {
            words.push((current, current_w, sep_style, sep_link.clone()));
        }
        if words.is_empty() {
            out.push(BodyLine::default());
            continue;
        }
        let mut line: Vec<LineAtom> = Vec::new();
        let mut line_w = 0usize;
        let flush = |line: &mut Vec<LineAtom>, out: &mut Vec<BodyLine>| {
            out.push(finish_line(line));
            line.clear();
        };
        for (word, word_w, sep, sep_link) in words {
            if word_w <= width {
                if !line.is_empty() {
                    if line_w + 1 + word_w > width {
                        flush(&mut line, &mut out);
                        line_w = 0;
                    } else {
                        line.push(LineAtom {
                            text: " ".to_owned(),
                            width: 1,
                            style: sep,
                            emoji: None,
                            hint: None,
                            link: sep_link.clone(),
                        });
                        line_w += 1;
                    }
                }
                for atom in word {
                    push_atom(&mut line, atom);
                }
                line_w += word_w;
            } else {
                if !line.is_empty() {
                    flush(&mut line, &mut out);
                    line_w = 0;
                }
                for atom in word {
                    if atom.width > width {
                        if !line.is_empty() {
                            flush(&mut line, &mut out);
                        }
                        push_atom(&mut line, atom);
                        flush(&mut line, &mut out);
                        line_w = 0;
                    } else {
                        if !line.is_empty() && line_w + atom.width > width {
                            flush(&mut line, &mut out);
                            line_w = 0;
                        }
                        push_atom(&mut line, atom);
                        line_w += atom.width;
                    }
                }
            }
        }
        if !line.is_empty() {
            flush(&mut line, &mut out);
        }
    }
    out
}

fn wrap_inline(
    inline: &Inline,
    width: usize,
    base: TuiStyle,
    show_spoilers: bool,
    emoji_ready: &dyn Fn(&MediaFile) -> bool,
) -> Vec<BodyLine> {
    let atoms = inline_atoms(inline, base, show_spoilers, emoji_ready);
    wrap_atoms(&atoms, width, base)
}

fn with_prefix(prefix: &str, style: TuiStyle, body: BodyLine) -> BodyLine {
    let shift = display_width(prefix);
    let mut spans = Vec::with_capacity(body.line.spans.len() + 1);
    spans.push(TuiSpan::styled(prefix.to_owned(), style));
    spans.extend(body.line.spans);
    BodyLine {
        line: Line::from(spans),
        emojis: body
            .emojis
            .into_iter()
            .map(|slot| EmojiSlot { col: slot.col + shift, file: slot.file })
            .collect(),
        emoji_files: body.emoji_files,
        links: body
            .links
            .into_iter()
            .map(|link| LineLink {
                start: link.start + shift,
                end: link.end + shift,
                ..link
            })
            .collect(),
    }
}

fn code_lines(text: &str, width: usize, style: TuiStyle) -> Vec<BodyLine> {
    if width == 0 {
        return Vec::new();
    }
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    let mut out = Vec::new();
    for raw in normalized.split('\n') {
        let mut atoms = Vec::new();
        let mut line_w = 0usize;
        for grapheme in raw.graphemes(true) {
            let w = display_width(grapheme);
            if line_w > 0 && line_w + w > width {
                out.push(finish_line(&atoms));
                atoms.clear();
                line_w = 0;
            }
            atoms.push(LineAtom {
                text: grapheme.to_owned(),
                width: w,
                style,
                emoji: None,
                hint: None,
                link: None,
            });
            line_w += w;
        }
        out.push(finish_line(&atoms));
    }
    out
}

/// The rich lines of one message: span styles, blocks, hidden/revealed spoilers, links,
/// mentions and custom emoji slots. `emoji_ready` says whether a custom emoji's image is
/// decoded and ready to draw; until then its `:name:` text stays in the line.
pub fn rich_lines(
    message: &Message,
    width: usize,
    now: i64,
    show_spoilers: bool,
    emoji_ready: &dyn Fn(&MediaFile) -> bool,
) -> Vec<BodyLine> {
    if message.deleted {
        return vec![BodyLine {
            line: Line::from(TuiSpan::styled(
                "[deleted]",
                TuiStyle::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::ITALIC),
            )),
            emojis: Vec::new(),
            emoji_files: Vec::new(),
            links: Vec::new(),
        }];
    }
    if message.text.is_empty() || width == 0 {
        return Vec::new();
    }
    let blocks = blocks_at(&message.text, &message.spans, now);
    let mut out = Vec::new();
    for block in blocks {
        match block {
            Block::Text(inline) => {
                out.extend(wrap_inline(
                    &inline,
                    width,
                    TuiStyle::default(),
                    show_spoilers,
                    emoji_ready,
                ));
            }
            Block::Heading { level, text } => {
                let base = match level {
                    1 => TuiStyle::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                    2 => TuiStyle::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                    _ => TuiStyle::default()
                        .fg(Color::LightYellow)
                        .add_modifier(Modifier::BOLD),
                };
                out.extend(wrap_inline(&text, width, base, show_spoilers, emoji_ready));
            }
            Block::Small(inline) => {
                out.extend(wrap_inline(
                    &inline,
                    width,
                    TuiStyle::default().fg(Color::DarkGray),
                    show_spoilers,
                    emoji_ready,
                ));
            }
            Block::Quote(inline) => {
                let inner_w = width.saturating_sub(2);
                let lines = wrap_inline(
                    &inline,
                    inner_w,
                    TuiStyle::default().fg(Color::Gray),
                    show_spoilers,
                    emoji_ready,
                );
                for line in lines {
                    out.push(with_prefix("│ ", TuiStyle::default().fg(Color::DarkGray), line));
                }
            }
            Block::Item { ordered, depth, number, text } => {
                let marker = if ordered {
                    format!("{number}.")
                } else {
                    "•".to_owned()
                };
                let indent = "  ".repeat(usize::from(depth.min(2)));
                let prefix = format!("{indent}{marker} ");
                let prefix_w = display_width(&prefix);
                let inner_w = width.saturating_sub(prefix_w).max(1);
                let lines = wrap_inline(
                    &text,
                    inner_w,
                    TuiStyle::default(),
                    show_spoilers,
                    emoji_ready,
                );
                let prefix_style = TuiStyle::default().fg(Color::DarkGray);
                if lines.is_empty() {
                    out.push(BodyLine {
                        line: Line::from(TuiSpan::styled(prefix, prefix_style)),
                        emojis: Vec::new(),
                        emoji_files: Vec::new(),
                        links: Vec::new(),
                    });
                } else {
                    for (ix, line) in lines.into_iter().enumerate() {
                        let first = if ix == 0 {
                            prefix.clone()
                        } else {
                            " ".repeat(prefix_w)
                        };
                        out.push(with_prefix(&first, prefix_style, line));
                    }
                }
            }
            Block::Code { language, text } => {
                let style = TuiStyle::default().fg(CODE_FG).bg(CODE_BG);
                if !language.is_empty() {
                    out.push(BodyLine {
                        line: Line::from(TuiSpan::styled(
                            format!(" {language}"),
                            TuiStyle::default().fg(Color::DarkGray).bg(CODE_BG),
                        )),
                        emojis: Vec::new(),
                        emoji_files: Vec::new(),
                        links: Vec::new(),
                    });
                }
                out.extend(code_lines(&text, width, style));
            }
        }
    }
    out
}

#[allow(dead_code)]
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() as i64)
}

/// The wrapped text of one message with its span styles, oldest-first reading order. Custom
/// emoji stay as `:name:` here; the pane uses [`rich_lines`] to decide when an image is ready.
#[allow(dead_code)]
pub fn message_lines(message: &Message, width: usize) -> Vec<Line<'static>> {
    rich_lines(message, width, unix_now(), false, &|_| false)
        .into_iter()
        .map(|body| body.line)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{MediaKind, Message};

    fn styled_message(text: &str, spans: &[(Range<usize>, Style)]) -> Message {
        let mut message = Message::plain("1", "Ada", text, 1, false);
        message.spans = spans
            .iter()
            .map(|(range, style)| Span {
                start: range.start as u32,
                end: range.end as u32,
                style: style.clone(),
            })
            .collect();
        message
    }

    fn span(text: &str, part: &str, style: Style) -> Span {
        let start = text.find(part).unwrap_or_else(|| panic!("{part:?} is not in {text:?}"));
        Span { start: start as u32, end: (start + part.len()) as u32, style }
    }

    #[test]
    fn width_counts_columns_not_bytes() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width("héllo"), 5);
        assert_eq!(display_width("👍"), 2);
        assert_eq!(display_width("👩‍👩‍👦"), 2);
    }

    #[test]
    fn unicode_emoji_widths_match_the_cases_phase_zero_looked_at() {
        // Skin tones, ZWJ sequences, flags, keycaps and VS16 presentation all take two cells.
        for grapheme in ["👍🏽", "👩‍💻", "👨‍👩‍👧‍👦", "🇺🇸", "1️⃣", "❤️", "👋🏽"] {
            assert_eq!(display_width(grapheme), 2, "{grapheme:?}");
        }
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

    #[test]
    fn spans_style_runs_and_survive_wrapping() {
        let text = "plain bold italic strike code link @Zoe";
        let spans = [
            (text.find("bold").unwrap()..text.find("bold").unwrap() + 4, Style::Bold),
            (text.find("italic").unwrap()..text.find("italic").unwrap() + 6, Style::Italic),
            (text.find("strike").unwrap()..text.find("strike").unwrap() + 6, Style::Strike),
            (text.find("code").unwrap()..text.find("code").unwrap() + 4, Style::Code),
            (
                text.find("link").unwrap()..text.find("link").unwrap() + 4,
                Style::Link { url: "https://example.org".into() },
            ),
            (
                text.find("@Zoe").unwrap()..text.find("@Zoe").unwrap() + 4,
                Style::Mention { kind: MentionKind::User, id: "u1".into() },
            ),
        ];
        let message = styled_message(text, &spans);
        let lines = rich_lines(&message, 200, 0, false, &|_| false);
        let line = &lines[0].line;
        let find_style = |needle: &str| {
            line.spans
                .iter()
                .find(|span| span.content.contains(needle))
                .unwrap_or_else(|| panic!("{needle} in {line:?}"))
                .style
        };
        assert!(find_style("bold").add_modifier.contains(Modifier::BOLD));
        assert!(find_style("italic").add_modifier.contains(Modifier::ITALIC));
        assert!(find_style("strike").add_modifier.contains(Modifier::CROSSED_OUT));
        assert_eq!(find_style("code").bg, Some(CODE_BG));
        assert!(find_style("link").add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(find_style("link").fg, Some(Color::Cyan));
        assert_eq!(find_style("@Zoe").fg, Some(Color::LightBlue));

        // Wrapping between words keeps each run's style on both sides of the break.
        let wrapped = rich_lines(&message, 12, 0, false, &|_| false);
        assert!(wrapped.len() > 1);
        assert!(wrapped.iter().any(|body| {
            body.line
                .spans
                .iter()
                .any(|span| span.content.contains("bold") && span.style.add_modifier.contains(Modifier::BOLD))
        }));
    }

    #[test]
    fn spoilers_stay_covered_until_revealed_and_keep_the_same_width() {
        let text = "before secret after";
        let start = text.find("secret").unwrap();
        let message = styled_message(text, &[(start..start + 6, Style::Spoiler)]);
        let hidden = rich_lines(&message, 40, 0, false, &|_| false);
        let shown = rich_lines(&message, 40, 0, true, &|_| false);
        let hidden_text = hidden[0].line.to_string();
        let shown_text = shown[0].line.to_string();
        assert!(!hidden_text.contains("secret"), "{hidden_text}");
        assert!(hidden_text.contains("██████"), "{hidden_text}");
        assert!(shown_text.contains("secret"), "{shown_text}");
        assert_eq!(display_width(&hidden_text), display_width(&shown_text));
        let hidden_style = &hidden[0].line.spans[1].style;
        assert_eq!(hidden_style.fg, Some(HIDDEN));
        assert_eq!(hidden_style.bg, Some(HIDDEN));
    }

    #[test]
    fn block_styles_render_headings_lists_quotes_and_code() {
        let text = "Title\none\ntwo\nquoted\nlet x = 1;";
        let mut message = Message::plain("1", "Ada", text, 1, false);
        message.spans = vec![
            span(text, "Title", Style::Heading { level: 1 }),
            span(text, "one", Style::ListItem { ordered: false, depth: 0 }),
            span(text, "two", Style::ListItem { ordered: false, depth: 0 }),
            span(text, "quoted", Style::Quote),
            span(text, "let x = 1;", Style::CodeBlock { language: "rust".into() }),
        ];
        let lines: Vec<String> = rich_lines(&message, 40, 0, false, &|_| false)
            .into_iter()
            .map(|body| body.line.to_string())
            .collect();
        assert_eq!(lines, ["Title", "• one", "• two", "│ quoted", " rust", "let x = 1;"]);
        let bodies = rich_lines(&message, 40, 0, false, &|_| false);
        assert!(bodies[0].line.spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(bodies[5].line.spans[0].style.bg, Some(CODE_BG));
    }

    #[test]
    fn ordered_lists_number_their_items() {
        let text = "first\nsecond";
        let mut message = Message::plain("1", "Ada", text, 1, false);
        message.spans = vec![
            span(text, "first", Style::ListItem { ordered: true, depth: 0 }),
            span(text, "second", Style::ListItem { ordered: true, depth: 0 }),
        ];
        let lines: Vec<String> = rich_lines(&message, 40, 0, false, &|_| false)
            .into_iter()
            .map(|body| body.line.to_string())
            .collect();
        assert_eq!(lines, ["1. first", "2. second"]);
    }

    #[test]
    fn custom_emoji_becomes_a_two_cell_slot_only_when_ready() {
        let text = "ship it :parrot: now";
        let mut message = Message::plain("1", "Ada", text, 1, false);
        let file = MediaFile::new("e1", MediaKind::Emoji);
        message.spans = vec![span(text, ":parrot:", Style::Emoji { file: file.clone() })];
        let waiting = rich_lines(&message, 40, 0, false, &|_| false);
        assert_eq!(waiting[0].line.to_string(), text);
        assert!(waiting[0].emojis.is_empty());

        let landed = rich_lines(&message, 40, 0, false, &|candidate| candidate.id == file.id);
        assert_eq!(landed[0].line.to_string(), "ship it    now");
        assert_eq!(landed[0].emojis, vec![EmojiSlot { col: 8, file }]);
    }

    #[test]
    fn a_line_never_exceeds_its_width() {
        let message = Message::plain("1", "Ada", "some words that need wrapping several times over", 1, false);
        for width in [4usize, 7, 12, 20] {
            for body in rich_lines(&message, width, 0, false, &|_| false) {
                assert!(display_width(&body.line.to_string()) <= width, "{:?}", body.line.to_string());
            }
        }
    }
}
