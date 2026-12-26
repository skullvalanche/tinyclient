//! Media fetching, off-thread decoding, the terminal image protocol and a bounded cache.
//!
//! Nothing here decodes or reads a file on the drawing thread. The event loop queues a `Job` for
//! the media worker (spawned in `main.rs`), and the worker answers with `Msg::Media(MediaEvent)`
//! carrying ready-to-draw ratatui-image protocols. The drawing thread only copies those
//! pre-encoded protocols into the ratatui buffer, wrapped in synchronized output by `main.rs`.
//!
//! The iTerm2 rules from Phase 0 are kept: `ratatui-image` is pinned to `=13.0.0-rc.4` because
//! 12.0.0 misdetects iTerm2, a GIF is sent once as the file itself through OSC 1337 so iTerm2
//! animates it (a partly visible GIF falls back to a sliced still), and images that are partly
//! scrolled out of view use one-cell-high slices while fully visible images use one escape.
//! Only files intersecting the message viewport are fetched or decoded; the cache is bounded by
//! entry count and an estimated byte weight.

use crate::app::Msg;
use crate::text;
use protocol::{AccountKey, Attachment, MediaFile, MediaKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Picker, ProtocolType};
use ratatui_image::protocol::iterm2::Iterm2;
use ratatui_image::protocol::Protocol;
use ratatui_image::sliced::{SignedPosition, SlicedImage, SlicedProtocol};
use ratatui_image::{FontSize, Image, Resize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::mpsc::Sender;

/// The cells a custom emoji image takes.
pub const EMOJI_COLS: u16 = 2;
pub const EMOJI_ROWS: u16 = 1;
/// Fallback cell size when no terminal query ran (tests, pipes).
pub const DEFAULT_FONT: FontSize = FontSize::new(10, 20);
/// Cache bounds: at most this many prepared images and this estimated byte weight.
pub const MAX_CACHE_ENTRIES: usize = 48;
pub const MAX_CACHE_WEIGHT: usize = 24 * 1024 * 1024;
/// A single picture in the message list is kept within these cell limits.
pub const MAX_IMAGE_COLS: u16 = 40;
pub const MAX_IMAGE_ROWS: u16 = 12;
pub const MAX_STICKER_COLS: u16 = 16;
pub const MAX_STICKER_ROWS: u16 = 8;
const MAX_DECODE_BYTES: u64 = 32 * 1024 * 1024;

/// Queries the terminal for its graphics protocol and cell size. Called once in `main` before
/// input starts, as `Picker` requires. `None` when the query fails.
pub(crate) fn query_picker() -> Option<Picker> {
    Picker::from_query_stdio_with_options(QueryStdioOptions::default())
        .ok()
        .map(|(picker, _)| picker)
}

/// One account-scoped file id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MediaId {
    pub account: AccountKey,
    pub id: String,
}

/// One prepared image at a cell size.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub account: AccountKey,
    pub id: String,
    pub cols: u16,
    pub rows: u16,
}

/// Ready-to-draw image protocols. `full` is one image for the whole box (a raw GIF for native
/// iTerm2 animation), `sliced` is one protocol per row for a partly visible box.
pub struct Prepared {
    pub full: Protocol,
    pub sliced: Option<SlicedProtocol>,
    pub weight: usize,
}

impl fmt::Debug for Prepared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prepared")
            .field("weight", &self.weight)
            .field("sliced", &self.sliced.is_some())
            .finish()
    }
}

impl Prepared {
    /// Draws the whole image into `rect` on the drawing thread.
    pub fn draw_full(&self, rect: Rect, buf: &mut Buffer) {
        Image::new(&self.full).render(rect, buf);
    }

    /// Draws the visible rows of a partly scrolled image at `(x, y)` relative to `area`.
    /// Returns false when no sliced form exists.
    pub fn draw_sliced(&self, area: Rect, x: i16, y: i16, buf: &mut Buffer) -> bool {
        let Some(sliced) = &self.sliced else {
            return false;
        };
        SlicedImage::new(sliced, SignedPosition::from((x, y))).render(area, buf);
        true
    }
}

/// What the media worker decoded.
pub enum MediaEvent {
    Ready {
        account: AccountKey,
        id: String,
        cols: u16,
        rows: u16,
        prepared: Prepared,
    },
    Failed {
        account: AccountKey,
        id: String,
        cols: u16,
        rows: u16,
    },
}

impl fmt::Debug for MediaEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MediaEvent::Ready { id, cols, rows, prepared, .. } => f
                .debug_struct("MediaEvent::Ready")
                .field("id", id)
                .field("cols", cols)
                .field("rows", rows)
                .field("prepared", prepared)
                .finish(),
            MediaEvent::Failed { id, cols, rows, .. } => f
                .debug_struct("MediaEvent::Failed")
                .field("id", id)
                .field("cols", cols)
                .field("rows", rows)
                .finish(),
        }
    }
}

pub struct Job {
    account: AccountKey,
    id: String,
    path: String,
    cols: u16,
    rows: u16,
    animated_gif: bool,
}

/// Starts the one media worker thread. Jobs are decoded and encoded there; answers go back to
/// the event loop as `Msg::Media`. The returned sender is stored in [`MediaState`].
pub fn spawn_worker(picker: Picker, events: Sender<Msg>) -> Sender<Job> {
    let (tx, rx) = std::sync::mpsc::channel::<Job>();
    let _ = std::thread::Builder::new()
        .name("tinyclient-tui-media".into())
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                let event = decode_job(&picker, &job);
                if events.send(Msg::Media(event)).is_err() {
                    break;
                }
            }
        });
    tx
}

/// Media state held in `App`: known file metadata, decoded protocols, in-flight asks/decodes
/// and the bounded cache.
pub struct MediaState {
    font: FontSize,
    worker: Option<Sender<Job>>,
    files: HashMap<MediaId, MediaFile>,
    entries: HashMap<CacheKey, Prepared>,
    order: VecDeque<CacheKey>,
    local_weight: usize,
    asked: HashMap<MediaId, u32>,
    decoding: HashSet<CacheKey>,
    local_failed: HashMap<MediaId, String>,
}

impl Default for MediaState {
    fn default() -> Self {
        MediaState {
            font: DEFAULT_FONT,
            worker: None,
            files: HashMap::new(),
            entries: HashMap::new(),
            order: VecDeque::new(),
            local_weight: 0,
            asked: HashMap::new(),
            decoding: HashSet::new(),
            local_failed: HashMap::new(),
        }
    }
}

/// What a file row or image placeholder says about a file's progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileState {
    Loading,
    Downloaded,
    Failed(String),
}

/// A visual attachment's image box.
#[derive(Debug, Clone)]
pub struct ImagePlan {
    pub file: MediaFile,
    pub cols: u16,
    pub rows: u16,
    pub fetch_size: u32,
    pub animated_gif: bool,
}

/// The rows an attachment contributes to the message layout, and its image box if it has one.
#[derive(Debug, Clone, Default)]
pub struct AttachmentRows {
    pub lines: Vec<Line<'static>>,
    pub image: Option<ImagePlan>,
}

/// A file chosen to represent an attachment visually.
pub fn shape(attachment: &Attachment) -> Shape {
    if attachment.view_once {
        return Shape::ViewOnce;
    }
    if attachment.sticker {
        let kind = attachment.file.kind;
        let image_name = attachment.name.to_ascii_lowercase();
        let is_image = matches!(
            kind,
            MediaKind::Image | MediaKind::Gif | MediaKind::Emoji | MediaKind::Icon
        ) || attachment.mime.starts_with("image/")
            || image_name.ends_with(".png")
            || image_name.ends_with(".gif")
            || image_name.ends_with(".webp");
        let has_poster = attachment.thumb.is_some()
            && (kind == MediaKind::Video
                || attachment.mime.starts_with("video/")
                || image_name.ends_with(".webm"));
        return if is_image || has_poster { Shape::Sticker } else { Shape::File };
    }
    match attachment.file.kind {
        MediaKind::Image | MediaKind::Emoji | MediaKind::Avatar | MediaKind::Icon => Shape::Image,
        MediaKind::Gif => Shape::Gif,
        _ => Shape::File,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Image,
    Gif,
    Sticker,
    ViewOnce,
    File,
}

impl Shape {
    fn is_visual(self) -> bool {
        matches!(self, Shape::Image | Shape::Gif | Shape::Sticker)
    }
}

fn chosen_file(attachment: &Attachment, shape: Shape) -> MediaFile {
    match shape {
        Shape::Gif => attachment.file.clone(),
        Shape::Sticker => {
            let webm = attachment.file.kind == MediaKind::Video
                || attachment.mime.starts_with("video/")
                || attachment.name.to_ascii_lowercase().ends_with(".webm");
            if webm {
                attachment.thumb.clone().unwrap_or_else(|| attachment.file.clone())
            } else if attachment.file.kind == MediaKind::Gif {
                attachment.file.clone()
            } else {
                attachment.thumb.clone().unwrap_or_else(|| attachment.file.clone())
            }
        }
        Shape::Image => attachment.thumb.clone().unwrap_or_else(|| attachment.file.clone()),
        _ => attachment.file.clone(),
    }
}

fn animated_gif(file: &MediaFile, attachment: &Attachment) -> bool {
    file.kind == MediaKind::Gif
        || attachment.mime.eq_ignore_ascii_case("image/gif")
        || attachment.name.to_ascii_lowercase().ends_with(".gif")
}

fn natural(attachment: &Attachment, chosen: &MediaFile) -> (u32, u32) {
    let f = &attachment.file;
    let (mut w, mut h) = if f.width > 0 && f.height > 0 {
        (f.width, f.height)
    } else if chosen.width > 0 && chosen.height > 0 {
        (chosen.width, chosen.height)
    } else {
        (0, 0)
    };
    if w == 0 || h == 0 {
        if let Some(t) = &attachment.thumb {
            if t.width > 0 && t.height > 0 {
                w = t.width;
                h = t.height;
            }
        }
    }
    if w == 0 || h == 0 {
        if attachment.sticker { (128, 128) } else { (240, 180) }
    } else {
        (w, h)
    }
}

/// The cell box an image occupies at `width` columns, never upscaled past its pixels.
pub fn image_cells(
    natural: (u32, u32),
    width: usize,
    font: FontSize,
    sticker: bool,
) -> (u16, u16) {
    let cell_w = f64::from(font.width.max(1));
    let cell_h = f64::from(font.height.max(1));
    let max_cols = (width as u16)
        .min(if sticker { MAX_STICKER_COLS } else { MAX_IMAGE_COLS })
        .max(1);
    let max_rows = if sticker { MAX_STICKER_ROWS } else { MAX_IMAGE_ROWS };
    let (pw, ph) = (f64::from(natural.0.max(1)), f64::from(natural.1.max(1)));
    let scale = ((f64::from(max_cols) * cell_w) / pw)
        .min((f64::from(max_rows) * cell_h) / ph)
        .min(1.0);
    let cols = ((pw * scale) / cell_w).ceil().clamp(1.0, f64::from(max_cols)) as u16;
    let rows = ((ph * scale) / cell_h).ceil().clamp(1.0, f64::from(max_rows)) as u16;
    (cols.max(1), rows.max(1))
}

/// Longest side in device pixels for `Request::Fetch` at this cell box.
pub fn fetch_size(cols: u16, rows: u16, font: FontSize) -> u32 {
    (u32::from(cols) * u32::from(font.width.max(1)))
        .max(u32::from(rows) * u32::from(font.height.max(1)))
}

/// `2.4 MB`, the way Finder says it. Copied from `gui/conversation/media.rs`.
pub fn size_label(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1000.;
    let mut unit = 0;
    while value >= 999.95 && unit < UNITS.len() - 1 {
        value /= 1000.;
        unit += 1;
    }
    if value < 10. && unit > 0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// `1:24`, or `1:02:03` past an hour.
pub fn duration_label(seconds: u32) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The word for a file's type on its row, copied from `gui/conversation/media.rs`.
pub fn type_label(attachment: &Attachment) -> String {
    if attachment.sticker {
        return "Sticker".to_owned();
    }
    if attachment.view_once {
        return match attachment.file.kind {
            MediaKind::Image | MediaKind::Gif => "View-once photo".to_owned(),
            MediaKind::Video => "View-once video".to_owned(),
            MediaKind::Audio => "View-once audio".to_owned(),
            _ => "View-once media".to_owned(),
        };
    }
    let extension = attachment.name.rsplit_once('.').map_or("", |(_, ext)| ext);
    if !extension.is_empty() && extension.len() <= 5 {
        return extension.to_uppercase();
    }
    match attachment.mime.split_once('/') {
        Some((_, sub)) if !sub.is_empty() => {
            sub.rsplit(['.', '-', '+']).next().unwrap_or(sub).to_uppercase()
        }
        _ => match attachment.file.kind {
            MediaKind::Video => "VIDEO".to_owned(),
            MediaKind::Audio => "AUDIO".to_owned(),
            MediaKind::Gif => "GIF".to_owned(),
            MediaKind::Image => "IMAGE".to_owned(),
            _ => "File".to_owned(),
        },
    }
}

impl MediaState {
    pub fn font(&self) -> FontSize {
        self.font
    }

    /// Sets the terminal's cell size and attaches the worker. Called once at startup.
    pub fn configure(&mut self, font: FontSize, worker: Sender<Job>) {
        self.font = font;
        self.worker = Some(worker);
    }

    /// Whether a media worker is attached, so fetched files can be decoded and drawn.
    pub fn has_worker(&self) -> bool {
        self.worker.is_some()
    }

    /// Clears local fetch/decode failures so files on screen can be tried again after a
    /// reconnect or reload.
    pub fn clear_local_failures(&mut self) {
        self.local_failed.clear();
    }

    /// Adds or refreshes metadata for one file. Returns whether anything changed.
    pub fn observe(&mut self, account: &AccountKey, file: &MediaFile) -> bool {
        let id = MediaId { account: account.clone(), id: file.id.clone() };
        let changed = match self.files.get(&id) {
            None => true,
            Some(old) => old != file,
        };
        if !changed {
            return false;
        }
        let old_path = self.files.get(&id).and_then(|old| old.path.clone());
        let new_path = file.path.clone();
        let path_changed = old_path != new_path;
        let old_failed = self.files.get(&id).and_then(|old| old.failed.clone());
        let new_failed = file.failed.clone();
        // Merge rather than replace, so a message still carrying an old path does not erase a
        // richer record from Fetch or Change::Media.
        let mut merged = self.files.get(&id).cloned().unwrap_or_else(|| file.clone());
        if file.path.is_some() {
            merged.path = file.path.clone();
            merged.failed = file.failed.clone();
        } else if file.failed.is_some() {
            merged.failed = file.failed.clone();
        }
        if file.width > 0 {
            merged.width = file.width;
        }
        if file.height > 0 {
            merged.height = file.height;
        }
        if file.bytes > 0 {
            merged.bytes = file.bytes;
        }
        if file.kind != MediaKind::File || merged.kind == MediaKind::File {
            merged.kind = file.kind;
        }
        if merged.id.is_empty() {
            merged.id = file.id.clone();
        }
        self.files.insert(id.clone(), merged);
        if path_changed || old_failed != new_failed {
            if new_path.is_some() || new_failed.is_some() || old_failed.is_some() {
                self.local_failed.remove(&id);
            }
            if path_changed && new_path.is_some() {
                // A changed path invalidates any decoded copy of the old file.
                let keys: Vec<CacheKey> =
                    self.entries.keys().filter(|key| key.account == id.account && key.id == id.id).cloned().collect();
                for key in keys {
                    if let Some(removed) = self.entries.remove(&key) {
                        self.local_weight = self.local_weight.saturating_sub(removed.weight);
                        self.order.retain(|known| known != &key);
                    }
                }
                self.decoding.retain(|key| !(key.account == id.account && key.id == id.id));
            }
        }
        true
    }

    /// The newest known metadata for `file`, falling back to the message's copy.
    pub fn effective(&self, account: &AccountKey, file: &MediaFile) -> MediaFile {
        let id = MediaId { account: account.clone(), id: file.id.clone() };
        let mut out = self.files.get(&id).cloned().unwrap_or_else(|| file.clone());
        if out.path.is_none() {
            out.path = file.path.clone();
        }
        if out.failed.is_none() {
            out.failed = file.failed.clone();
        }
        if out.width == 0 {
            out.width = file.width;
        }
        if out.height == 0 {
            out.height = file.height;
        }
        if out.bytes == 0 {
            out.bytes = file.bytes;
        }
        out
    }

    pub fn file_state(&self, account: &AccountKey, file: &MediaFile) -> FileState {
        let id = MediaId { account: account.clone(), id: file.id.clone() };
        if let Some(reason) = self.local_failed.get(&id) {
            return FileState::Failed(reason.clone());
        }
        let effective = self.effective(account, file);
        if let Some(reason) = effective.failed.filter(|reason| !reason.is_empty()) {
            return FileState::Failed(reason);
        }
        if effective.path.as_deref().is_some_and(|path| !path.is_empty()) {
            FileState::Downloaded
        } else {
            FileState::Loading
        }
    }

    /// Whether a custom emoji's two-by-one image is decoded and ready to draw.
    pub fn ready(&self, account: &AccountKey, file: &MediaFile) -> bool {
        self.entries.contains_key(&CacheKey {
            account: account.clone(),
            id: file.id.clone(),
            cols: EMOJI_COLS,
            rows: EMOJI_ROWS,
        })
    }

    pub fn get(&self, account: &AccountKey, id: &str, cols: u16, rows: u16) -> Option<&Prepared> {
        self.entries.get(&CacheKey {
            account: account.clone(),
            id: id.to_owned(),
            cols,
            rows,
        })
    }

    pub fn needs_fetch(&self, account: &AccountKey, id: &str, size: u32) -> bool {
        let key = MediaId { account: account.clone(), id: id.to_owned() };
        if self.local_failed.contains_key(&key) {
            return false;
        }
        !self.asked.get(&key).is_some_and(|asked| *asked >= size)
    }

    pub fn mark_asked(&mut self, account: &AccountKey, ids: &[String], size: u32) {
        for id in ids {
            self.asked
                .insert(MediaId { account: account.clone(), id: id.clone() }, size);
        }
    }

    /// A failed Fetch is not retried automatically until a reconnect or a file change clears it.
    pub fn fetch_failed(&mut self, account: &AccountKey, ids: &[String]) {
        for id in ids {
            let key = MediaId { account: account.clone(), id: id.clone() };
            self.local_failed.insert(key.clone(), "couldn't load".to_owned());
            self.asked.remove(&key);
        }
    }

    /// Queues decoding for a file already on disk. Returns whether a job was queued.
    pub fn want_decode(
        &mut self,
        account: &AccountKey,
        file: &MediaFile,
        cols: u16,
        rows: u16,
        animated_gif: bool,
    ) -> bool {
        let mid = MediaId { account: account.clone(), id: file.id.clone() };
        let key = CacheKey {
            account: account.clone(),
            id: file.id.clone(),
            cols,
            rows,
        };
        if self.entries.contains_key(&key)
            || self.decoding.contains(&key)
            || self.local_failed.contains_key(&mid)
        {
            return false;
        }
        let effective = self.effective(account, file);
        if effective.failed.is_some() {
            return false;
        }
        let Some(path) = effective.path.filter(|path| !path.is_empty()) else {
            return false;
        };
        let Some(worker) = &self.worker else {
            return false;
        };
        let job = Job {
            account: account.clone(),
            id: file.id.clone(),
            path,
            cols,
            rows,
            animated_gif,
        };
        if worker.send(job).is_ok() {
            self.decoding.insert(key);
            true
        } else {
            self.local_failed.insert(mid, "couldn't load image".to_owned());
            true
        }
    }

    /// Applies a worker answer. Returns whether visible state changed.
    pub fn on_event(&mut self, event: MediaEvent) -> bool {
        match event {
            MediaEvent::Ready { account, id, cols, rows, prepared } => {
                let key = CacheKey { account: account.clone(), id: id.clone(), cols, rows };
                self.decoding.remove(&key);
                self.local_failed.remove(&MediaId { account, id: id.clone() });
                self.insert_prepared(key, prepared);
                true
            }
            MediaEvent::Failed { account, id, cols, rows } => {
                let key = CacheKey { account: account.clone(), id: id.clone(), cols, rows };
                self.decoding.remove(&key);
                self.local_failed.insert(
                    MediaId { account, id },
                    "couldn't load image".to_owned(),
                );
                true
            }
        }
    }

    fn insert_prepared(&mut self, key: CacheKey, prepared: Prepared) {
        if let Some(old) = self.entries.remove(&key) {
            self.local_weight = self.local_weight.saturating_sub(old.weight);
            self.order.retain(|known| known != &key);
        }
        self.local_weight += prepared.weight;
        self.order.push_back(key.clone());
        self.entries.insert(key, prepared);
        while self.entries.len() > MAX_CACHE_ENTRIES
            || (self.local_weight > MAX_CACHE_WEIGHT && self.entries.len() > 1)
        {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(removed) = self.entries.remove(&old) {
                self.local_weight = self.local_weight.saturating_sub(removed.weight);
            }
        }
    }

    #[cfg(test)]
    pub fn cache_len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn cache_weight(&self) -> usize {
        self.local_weight
    }

    #[cfg(test)]
    pub fn insert_for_test(&mut self, key: CacheKey, prepared: Prepared) {
        self.insert_prepared(key, prepared);
    }
}

impl Job {
    #[cfg(test)]
    pub(crate) fn parts(&self) -> (&str, u16, u16, bool) {
        (&self.id, self.cols, self.rows, self.animated_gif)
    }
}

fn status_words(state: &FileState) -> (String, Style) {
    match state {
        FileState::Loading => ("loading…".to_owned(), Style::default().fg(Color::DarkGray)),
        FileState::Downloaded => ("downloaded".to_owned(), Style::default().fg(Color::DarkGray)),
        FileState::Failed(reason) => {
            let words = if reason.is_empty() {
                "couldn't download".to_owned()
            } else {
                format!("couldn't download: {reason}")
            };
            (words, Style::default().fg(Color::LightRed))
        }
    }
}

fn row_meta(attachment: &Attachment, state: &FileState) -> String {
    let mut meta = type_label(attachment);
    if attachment.file.bytes > 0 {
        meta.push_str(" · ");
        meta.push_str(&size_label(attachment.file.bytes));
    }
    if attachment.duration > 0 {
        meta.push_str(" · ");
        meta.push_str(&duration_label(attachment.duration));
    }
    let (words, _) = status_words(state);
    if !words.is_empty() {
        meta.push_str(" · ");
        meta.push_str(&words);
    }
    meta
}

fn file_row(name: &str, label: &str, meta: &str, state: &FileState, width: usize) -> Line<'static> {
    let dim = Style::default().fg(Color::DarkGray);
    let (_, tone) = status_words(state);
    let prefix = format!("{label} ");
    let prefix_w = text::display_width(&prefix);
    let avail = width.saturating_sub(prefix_w).max(1);
    let name_text = if name.is_empty() { "file" } else { name };
    // Give the name up to three fifths of the row, then fit the metadata after it.
    let max_name = ((avail * 3) / 5).max(1).min(avail);
    let shown_name = text::truncate(name_text, max_name);
    let name_w = text::display_width(&shown_name);
    let meta_avail = avail.saturating_sub(name_w + 2);
    let shown_meta = if meta_avail > 0 {
        text::truncate(meta, meta_avail)
    } else {
        String::new()
    };
    let mut spans = vec![Span::styled(prefix, dim)];
    if !shown_name.is_empty() {
        spans.push(Span::styled(
            shown_name,
            Style::default().add_modifier(Modifier::BOLD),
        ));
    }
    if !shown_meta.is_empty() {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(shown_meta, tone));
    }
    Line::from(spans)
}

/// The rows and optional image box of one attachment at `width` columns.
pub fn attachment_rows(
    attachment: &Attachment,
    width: usize,
    font: FontSize,
    show_spoilers: bool,
    media: Option<(&MediaState, &AccountKey)>,
) -> AttachmentRows {
    let shape = shape(attachment);
    let hidden = attachment.spoiler && !show_spoilers;
    let state = match media {
        Some((media, account)) => media.file_state(account, &chosen_file(attachment, shape)),
        None => match attachment.file.path.as_ref() {
            Some(path) if !path.is_empty() => FileState::Downloaded,
            _ => match &attachment.file.failed {
                Some(reason) => FileState::Failed(reason.clone()),
                None => FileState::Loading,
            },
        },
    };
    if hidden {
        let meta = row_meta(attachment, &state);
        let label = "████";
        return AttachmentRows {
            lines: vec![file_row("Spoiler", label, &meta, &state, width)],
            image: None,
        };
    }
    if shape.is_visual() {
        let file = chosen_file(attachment, shape);
        let natural = natural(attachment, &file);
        let sticker = shape == Shape::Sticker;
        let (cols, rows) = image_cells(natural, width, font, sticker);
        let fetch_size = fetch_size(cols, rows, font);
        let meta = row_meta(attachment, &state);
        let name = if attachment.name.is_empty() { "image" } else { &attachment.name };
        let label = if shape == Shape::Gif { "▣" } else if sticker { "★" } else { "▣" };
        let mut lines = Vec::with_capacity(usize::from(rows));
        lines.push(file_row(name, label, &meta, &state, width));
        for _ in 1..rows {
            lines.push(Line::default());
        }
        return AttachmentRows {
            lines,
            image: Some(ImagePlan {
                file: file.clone(),
                cols,
                rows,
                fetch_size,
                animated_gif: animated_gif(&file, attachment),
            }),
        };
    }
    let name = if attachment.name.is_empty() { "file" } else { &attachment.name };
    let meta = row_meta(attachment, &state);
    let label = if shape == Shape::ViewOnce { "◆" } else { "▤" };
    AttachmentRows {
        lines: vec![file_row(name, label, &meta, &state, width)],
        image: None,
    }
}

// ---------------------------------------------------------------------------------------------
// Worker: file read, decode and terminal encoding happen only here.

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub(crate) fn raw_iterm2_protocol(payload: &[u8], cols: u16, rows: u16) -> Protocol {
    let b64 = base64_encode(payload);
    let data = format!(
        "\x1b]1337;File=inline=1;size={};width={};height={};preserveAspectRatio=0:{}\x07",
        payload.len(),
        cols,
        rows,
        b64
    );
    Protocol::ITerm2(Iterm2 { data, size: Size::new(cols, rows) })
}

fn protocol_bytes(protocol: &Protocol) -> usize {
    match protocol {
        Protocol::ITerm2(iterm2) => iterm2.data.len(),
        _ => 1024,
    }
}

fn weight_of(cols: u16, rows: u16, full: &Protocol, sliced: &Option<SlicedProtocol>) -> usize {
    let cells = usize::from(cols) * usize::from(rows);
    let sliced_part = if sliced.is_some() { cells * 192 } else { 0 };
    protocol_bytes(full) + sliced_part + cells * 64 + 512
}

fn decode_job(picker: &Picker, job: &Job) -> MediaEvent {
    match decode_inner(picker, job) {
        Ok(prepared) => MediaEvent::Ready {
            account: job.account.clone(),
            id: job.id.clone(),
            cols: job.cols,
            rows: job.rows,
            prepared,
        },
        Err(_) => MediaEvent::Failed {
            account: job.account.clone(),
            id: job.id.clone(),
            cols: job.cols,
            rows: job.rows,
        },
    }
}

fn decode_inner(picker: &Picker, job: &Job) -> Result<Prepared, String> {
    let metadata = std::fs::metadata(&job.path).map_err(|err| err.to_string())?;
    if metadata.len() > MAX_DECODE_BYTES {
        return Err("file is too large to draw inline".to_owned());
    }
    let bytes = std::fs::read(&job.path).map_err(|err| err.to_string())?;
    let size = Size::new(job.cols, job.rows);
    let gif_bytes = bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a");
    if (job.animated_gif || gif_bytes) && picker.protocol_type() == ProtocolType::Iterm2 {
        // Send the GIF once as the file itself; iTerm2 animates it. The sliced still is used only
        // while the box is partly outside the viewport.
        let full = raw_iterm2_protocol(&bytes, job.cols, job.rows);
        let still = image::load_from_memory(&bytes).map_err(|err| err.to_string())?;
        let sliced = if job.rows > 1 {
            SlicedProtocol::new_with_resize(picker, still, size, Resize::Fit(None)).ok()
        } else {
            None
        };
        let weight = weight_of(job.cols, job.rows, &full, &sliced);
        return Ok(Prepared { full, sliced, weight });
    }
    let image = image::load_from_memory(&bytes).map_err(|err| err.to_string())?;
    let full = picker
        .new_protocol(image.clone(), size, Resize::Fit(None))
        .map_err(|err| err.to_string())?;
    let sliced = if job.rows > 1 {
        SlicedProtocol::new_with_resize(picker, image, size, Resize::Fit(None)).ok()
    } else {
        None
    };
    let weight = weight_of(job.cols, job.rows, &full, &sliced);
    Ok(Prepared { full, sliced, weight })
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{AccountKey, MediaKind, Network};

    fn account() -> AccountKey {
        AccountKey { network: Network::Discord, account: "1".into() }
    }

    #[test]
    fn file_sizes_and_durations_read_like_finder() {
        assert_eq!(size_label(900), "900 bytes");
        assert_eq!(size_label(2_400_000), "2.4 MB");
        assert_eq!(size_label(12_000_000), "12 MB");
        assert_eq!(duration_label(84), "1:24");
        assert_eq!(duration_label(3723), "1:02:03");
    }

    #[test]
    fn image_cells_fit_width_and_cap_their_height() {
        let font = DEFAULT_FONT;
        let (cols, rows) = image_cells((800, 600), 32, font, false);
        assert!(cols <= 32, "{cols}");
        assert!(rows <= MAX_IMAGE_ROWS, "{rows}");
        assert!(rows >= 1 && cols >= 1);
        let (cols, rows) = image_cells((128, 128), 60, font, true);
        assert!(cols <= MAX_STICKER_COLS && rows <= MAX_STICKER_ROWS);
        // A tiny picture is not upscaled past one cell.
        assert_eq!(image_cells((8, 8), 60, font, false), (1, 1));
    }

    #[test]
    fn file_rows_and_hidden_spoilers_render() {
        let mut file = MediaFile::new("f1", MediaKind::File);
        file.bytes = 2_400_000;
        file.path = Some("/tmp/report.pdf".into());
        let mut attachment = Attachment::new("report.pdf", file);
        attachment.mime = "application/pdf".into();
        let rows = attachment_rows(&attachment, 60, DEFAULT_FONT, false, None);
        assert_eq!(rows.lines.len(), 1);
        let line = rows.lines[0].to_string();
        assert!(line.contains("report.pdf"), "{line}");
        assert!(line.contains("PDF"), "{line}");
        assert!(line.contains("2.4 MB"), "{line}");
        assert!(line.contains("downloaded"), "{line}");
        assert!(rows.image.is_none());

        attachment.spoiler = true;
        let hidden = attachment_rows(&attachment, 60, DEFAULT_FONT, false, None);
        assert!(hidden.lines[0].to_string().contains("Spoiler"));
        assert!(!hidden.lines[0].to_string().contains("report.pdf"));
        let shown = attachment_rows(&attachment, 60, DEFAULT_FONT, true, None);
        assert!(shown.lines[0].to_string().contains("report.pdf"));
    }

    #[test]
    fn an_image_gets_a_box_from_its_declared_size_before_any_bytes_arrive() {
        let mut file = MediaFile::new("p1", MediaKind::Image);
        file.width = 800;
        file.height = 600;
        let attachment = Attachment::new("sunset.jpg", file);
        let rows = attachment_rows(&attachment, 32, DEFAULT_FONT, false, None);
        let image = rows.image.expect("image box");
        assert_eq!(rows.lines.len(), usize::from(image.rows));
        assert!(image.cols <= 32);
        assert!(image.fetch_size > 0);
        assert!(!image.animated_gif);
        assert!(rows.lines[0].to_string().contains("sunset.jpg"));
    }

    #[test]
    fn a_sticker_uses_a_smaller_box_and_its_poster_when_it_is_webm() {
        let mut file = MediaFile::new("s1", MediaKind::Video);
        file.width = 512;
        file.height = 512;
        let mut thumb = MediaFile::new("s1:thumb", MediaKind::Image);
        thumb.width = 128;
        thumb.height = 128;
        let mut attachment = Attachment::new("sticker.webm", file);
        attachment.mime = "video/webm".into();
        attachment.sticker = true;
        attachment.thumb = Some(thumb);
        let rows = attachment_rows(&attachment, 40, DEFAULT_FONT, false, None);
        let image = rows.image.expect("sticker box");
        assert_eq!(image.file.id, "s1:thumb");
        assert!(image.cols <= MAX_STICKER_COLS);
    }

    #[test]
    fn observe_and_change_media_track_paths_and_failures() {
        let mut media = MediaState::default();
        let account = account();
        let mut file = MediaFile::new("m1", MediaKind::Image);
        assert!(media.observe(&account, &file));
        assert_eq!(media.file_state(&account, &file), FileState::Loading);
        assert!(media.needs_fetch(&account, "m1", 800));
        media.mark_asked(&account, &["m1".into()], 800);
        assert!(!media.needs_fetch(&account, "m1", 800));
        assert!(media.needs_fetch(&account, "m1", 1200));

        file.path = Some("/tmp/m1.png".into());
        assert!(media.observe(&account, &file));
        assert_eq!(media.file_state(&account, &file), FileState::Downloaded);
        file.failed = Some("Offline".into());
        media.observe(&account, &file);
        assert!(matches!(media.file_state(&account, &file), FileState::Failed(_)));
        media.fetch_failed(&account, &["m2".into()]);
        assert!(!media.needs_fetch(&account, "m2", 100));
    }

    #[test]
    fn iterm2_escape_sizes_the_image_in_cells_and_carries_the_payload() {
        let protocol = raw_iterm2_protocol(b"GIF89a", 20, 8);
        let Protocol::ITerm2(iterm2) = protocol else {
            panic!("expected iTerm2 protocol");
        };
        assert_eq!(iterm2.size, Size::new(20, 8));
        assert!(iterm2.data.starts_with("\x1b]1337;File=inline=1;size=6;width=20;height=8;preserveAspectRatio=0:"));
        assert!(iterm2.data.ends_with("\x07"));
    }

    #[test]
    fn a_real_png_decodes_off_thread_into_a_drawable_protocol() {
        let dir = std::env::temp_dir().join(format!("tinyclient-tui-media-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("pixel.png");
        let image = image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255]));
        image.save(&path).expect("write test png");
        let job = Job {
            account: account(),
            id: "p1".into(),
            path: path.to_string_lossy().into_owned(),
            cols: 2,
            rows: 1,
            animated_gif: false,
        };
        let picker = Picker::halfblocks();
        match decode_job(&picker, &job) {
            MediaEvent::Ready { prepared, cols, rows, .. } => {
                assert_eq!((cols, rows), (2, 1));
                assert!(prepared.weight > 0);
                assert!(prepared.sliced.is_none());
                let mut buf = Buffer::empty(Rect::new(0, 0, 2, 1));
                prepared.draw_full(Rect::new(0, 0, 2, 1), &mut buf);
            }
            MediaEvent::Failed { .. } => panic!("decode failed"),
        }
        let mut missing = job;
        missing.path = dir.join("missing.png").to_string_lossy().into_owned();
        assert!(matches!(decode_job(&picker, &missing), MediaEvent::Failed { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_emoji_is_ready_only_at_two_cells_by_one() {
        let mut media = MediaState::default();
        let account = account();
        let file = MediaFile::new("e1", MediaKind::Emoji);
        assert!(!media.ready(&account, &file));
        let prepared = Prepared {
            full: raw_iterm2_protocol(b"x", 2, 1),
            sliced: None,
            weight: 10,
        };
        media.insert_for_test(
            CacheKey {
                account: account.clone(),
                id: "e1".into(),
                cols: EMOJI_COLS,
                rows: EMOJI_ROWS,
            },
            prepared,
        );
        assert!(media.ready(&account, &file));
        let other_account = AccountKey { network: Network::Slack, account: "2".into() };
        assert!(!media.ready(&other_account, &file));
    }

    #[test]
    fn the_cache_is_bounded_by_entries() {
        let mut media = MediaState::default();
        let account = account();
        for index in 0..(MAX_CACHE_ENTRIES + 5) {
            let key = CacheKey {
                account: account.clone(),
                id: format!("f{index}"),
                cols: 2,
                rows: 1,
            };
            let prepared = Prepared {
                full: raw_iterm2_protocol(b"x", 2, 1),
                sliced: None,
                weight: 100,
            };
            media.insert_for_test(key, prepared);
        }
        assert_eq!(media.cache_len(), MAX_CACHE_ENTRIES);
        assert!(media.cache_weight() <= MAX_CACHE_WEIGHT);
        assert!(media.get(&account, "f0", 2, 1).is_none());
        assert!(media.get(&account, &format!("f{}", MAX_CACHE_ENTRIES + 4), 2, 1).is_some());
    }
}
