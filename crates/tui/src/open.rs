//! Links and files a message offers to open, with the Desktop client's guards.
//!
//! A link is only ever `http`, `https` or `mailto` (with the desktop's address-only `mailto`
//! rule and Telegram web upgrade). A file is only opened when its type is on a small safe list;
//! executable and unknown types are refused, and every opened file is copied under its own name
//! and marked as downloaded (quarantined) before `/usr/bin/open` is given its path. The launcher
//! is behind [`Launcher`] so tests can check the exact argument and never start an app.

use protocol::link::{Destination, Risk};
use protocol::{AccountKey, Attachment, Card, MediaFile, MediaKind, Message, Span, Style};
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// A file's extension policy. Unknown is unsafe, like the desktop rule for downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileSafety {
    Safe,
    Dangerous,
    Unknown,
}

/// A launchable link after the desktop's scheme and destination checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkTarget {
    /// Exactly what is handed to the system opener.
    pub target: String,
    /// What the message showed for it.
    pub label: String,
    /// The visible words differ from the destination (a masked link).
    pub masked: bool,
    /// A desktop-style warning about the destination, shown before opening.
    pub warning: Option<String>,
    /// Whether the chooser must show this destination before it opens.
    pub confirm: bool,
}

/// A message attachment that can be fetched and then opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTarget {
    pub account: AccountKey,
    pub file: MediaFile,
    pub name: String,
    pub disk_name: String,
    pub safety: FileSafety,
}

/// One entry in the link/file chooser or a mouse click target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenItem {
    Link(LinkTarget),
    File(FileTarget),
}

/// The small chooser shown when a message has more than one target, or a link needs confirming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chooser {
    pub items: Vec<OpenItem>,
    pub selected: usize,
}

impl Chooser {
    pub fn new(items: Vec<OpenItem>) -> Chooser {
        Chooser { items, selected: 0 }
    }

    pub fn move_by(&mut self, delta: isize) -> bool {
        if self.items.is_empty() {
            return false;
        }
        let last = self.items.len() - 1;
        let next = if delta < 0 {
            self.selected.saturating_sub(delta.unsigned_abs())
        } else {
            self.selected.saturating_add(delta as usize).min(last)
        };
        let changed = next != self.selected;
        self.selected = next;
        changed
    }

    pub fn current(&self) -> Option<&OpenItem> {
        self.items.get(self.selected)
    }
}

/// The launcher seam. The real one runs `/usr/bin/open` with the argument directly.
pub trait Launcher {
    fn open(&mut self, argument: &str) -> Result<(), String>;
}

#[cfg_attr(test, allow(dead_code))]
pub struct SystemLauncher;

impl Launcher for SystemLauncher {
    fn open(&mut self, argument: &str) -> Result<(), String> {
        ensure_argument(argument)?;
        let status = std::process::Command::new("/usr/bin/open")
            .arg(argument)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| "This Mac could not open it.".to_owned())?;
        if status.success() {
            Ok(())
        } else {
            Err("This Mac could not open it.".to_owned())
        }
    }
}

/// Test-only default so no test can launch a real app by accident.
#[cfg(test)]
pub struct NullLauncher;

#[cfg(test)]
impl Launcher for NullLauncher {
    fn open(&mut self, argument: &str) -> Result<(), String> {
        ensure_argument(argument)
    }
}

/// Refuses anything that could be taken as an option by `/usr/bin/open`.
pub fn ensure_argument(argument: &str) -> Result<(), String> {
    if argument.is_empty()
        || argument.starts_with('-')
        || argument.contains('\0')
        || argument.chars().any(char::is_control)
    {
        return Err("Refused to open an unsafe target.".to_owned());
    }
    Ok(())
}

fn is_mailto(url: &str) -> bool {
    url.get(..7).is_some_and(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
        && url.len() <= 2048
        && !url.chars().any(|c| c.is_whitespace() || c.is_control() || c == '"')
}

fn mail_address(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

fn https_telegram_web(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.eq_ignore_ascii_case("t.me") || host.eq_ignore_ascii_case("telegram.me") {
        Some(format!("https://{rest}"))
    } else {
        None
    }
}

fn bare(text: &str) -> String {
    let mut out = text.trim();
    for scheme in ["https://", "http://", "mailto:"] {
        if out.len() >= scheme.len() && out[..scheme.len()].eq_ignore_ascii_case(scheme) {
            out = &out[scheme.len()..];
            break;
        }
    }
    out.trim_end_matches('/').to_ascii_lowercase()
}

/// Whether the visible words read as the destination itself, as the desktop's copy/plain guard
/// does for a masked link.
pub fn link_reads_as(label: &str, target: &str) -> bool {
    bare(label) == bare(target)
}

struct PreparedUrl {
    target: String,
    warning: Option<String>,
    suspicious: bool,
}

fn prepare_url(raw: &str) -> Result<PreparedUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err("That is not a link.".to_owned());
    }
    if is_mailto(trimmed) {
        let target = mail_address(trimmed).to_owned();
        if target.len() <= 7 {
            return Err("That is not a link.".to_owned());
        }
        return Ok(PreparedUrl { target, warning: None, suspicious: false });
    }
    let upgraded = https_telegram_web(trimmed);
    let url = upgraded.as_deref().unwrap_or(trimmed);
    let dest = Destination::parse(url).ok_or_else(|| "Only http, https and mailto links are opened.".to_owned())?;
    let suspicious = dest.risk == Risk::Lookalike || dest.has_userinfo;
    let mut warning = match dest.risk {
        Risk::Lookalike => Some(format!(
            "Careful: this name mixes alphabets or uses letters that look like Latin ones. Its real host is {}.",
            dest.host
        )),
        Risk::Idn => Some(format!(
            "This site's name uses letters outside A to Z. Its address on the internet is {}.",
            dest.host
        )),
        Risk::None => None,
    };
    if dest.has_userinfo {
        let note = "Careful: the part before the @ is a user name, not the site.";
        warning = Some(match warning {
            Some(warning) => format!("{warning} {note}"),
            None => note.to_owned(),
        });
    }
    let target = dest.target(false);
    if target.starts_with('-') {
        return Err("That is not a link.".to_owned());
    }
    Ok(PreparedUrl { target, warning, suspicious })
}

/// A link from message text: its visible words decide whether it is masked.
pub fn span_link_item(raw: &str, label: &str) -> Result<LinkTarget, String> {
    let prepared = prepare_url(raw)?;
    let shown = if label.trim().is_empty() { prepared.target.clone() } else { label.trim().to_owned() };
    let masked = !shown.is_empty() && !link_reads_as(&shown, &prepared.target);
    Ok(LinkTarget {
        confirm: masked || prepared.suspicious || prepared.warning.is_some(),
        target: prepared.target,
        label: shown,
        masked,
        warning: prepared.warning,
    })
}

fn looks_like_address(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("www.")
    {
        return true;
    }
    let host = text.split(['/', '?', '#']).next().unwrap_or("");
    match host.rsplit_once('.') {
        Some((head, tld)) => {
            !head.is_empty()
                && tld.len() >= 2
                && tld.chars().all(|c| c.is_alphabetic())
        }
        None => false,
    }
}

/// A labelled link from a preview card or action button. A label that itself looks like an
/// address and does not match the destination is treated like a masked link.
pub fn labeled_link_item(raw: &str, label: &str) -> Result<LinkTarget, String> {
    let prepared = prepare_url(raw)?;
    let shown = if label.trim().is_empty() { prepared.target.clone() } else { label.trim().to_owned() };
    let masked = !shown.is_empty()
        && !link_reads_as(&shown, &prepared.target)
        && looks_like_address(&shown);
    Ok(LinkTarget {
        confirm: masked || prepared.suspicious || prepared.warning.is_some(),
        target: prepared.target,
        label: shown,
        masked,
        warning: prepared.warning,
    })
}

fn push_link(items: &mut Vec<OpenItem>, item: LinkTarget) {
    if let Some(OpenItem::Link(existing)) = items
        .iter_mut()
        .find(|held| matches!(held, OpenItem::Link(link) if link.target == item.target))
    {
        if item.masked && !existing.masked {
            existing.masked = true;
            existing.label = item.label;
        }
        existing.confirm |= item.confirm;
        if existing.warning.is_none() {
            existing.warning = item.warning;
        }
        return;
    }
    items.push(OpenItem::Link(item));
}

fn overlaps(a_start: u32, a_end: u32, b_start: u32, b_end: u32) -> bool {
    a_start < b_end && b_start < a_end
}

fn text_slice(text: &str, start: u32, end: u32) -> Option<&str> {
    let (start, end) = (start as usize, end as usize);
    if start > end || end > text.len() {
        return None;
    }
    text.get(start..end)
}

fn collect_spans(items: &mut Vec<OpenItem>, text: &str, spans: &[Span], show_spoilers: bool) {
    let mut links: Vec<&Span> = spans.iter().filter(|span| matches!(span.style, Style::Link { .. })).collect();
    links.sort_by_key(|span| span.start);
    let spoilers: Vec<&Span> = spans.iter().filter(|span| matches!(span.style, Style::Spoiler)).collect();
    for span in links {
        let Style::Link { url } = &span.style else {
            continue;
        };
        if !show_spoilers
            && spoilers
                .iter()
                .any(|spoiler| overlaps(span.start, span.end, spoiler.start, spoiler.end))
        {
            continue;
        }
        let Some(label) = text_slice(text, span.start, span.end) else {
            continue;
        };
        if let Ok(item) = span_link_item(url, label) {
            push_link(items, item);
        }
    }
}

fn collect_card(items: &mut Vec<OpenItem>, card: &Card, show_spoilers: bool) {
    if !card.title_link.is_empty() {
        if let Ok(item) = labeled_link_item(&card.title_link, &card.title) {
            push_link(items, item);
        }
    }
    if !card.author_link.is_empty() {
        if let Ok(item) = labeled_link_item(&card.author_link, &card.author) {
            push_link(items, item);
        }
    }
    collect_spans(items, &card.text, &card.text_spans, show_spoilers);
    for action in &card.actions {
        if let Ok(item) = labeled_link_item(&action.url, &action.label) {
            push_link(items, item);
        }
    }
}

/// Audio, video, voice and view-once attachments are outside the terminal client's opening scope.
pub fn out_of_scope(attachment: &Attachment) -> bool {
    if attachment.view_once || attachment.round {
        return true;
    }
    if matches!(attachment.file.kind, MediaKind::Audio | MediaKind::Video) {
        return true;
    }
    if !attachment.waveform.is_empty() {
        return true;
    }
    let mime = attachment.mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if mime.starts_with("audio/") || mime.starts_with("video/") {
        return true;
    }
    let ext = extension_of(&disk_name(&attachment.name));
    AUDIO_VIDEO_EXT.contains(&ext.as_str())
}

const AUDIO_VIDEO_EXT: &[&str] = &[
    "mp3", "m4a", "aac", "ogg", "oga", "opus", "wav", "flac", "amr", "caf", "aiff", "aif", "wma", "mka", "mp4",
    "m4v", "mov", "webm", "mkv", "avi", "wmv", "flv", "mpg", "mpeg", "3gp", "3g2", "ogv", "ts", "m2ts", "vob",
];

const SAFE_EXT: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "tif", "tiff", "heic", "heif", "avif", "ico", "txt", "text", "md",
    "markdown", "rst", "log", "csv", "tsv", "json", "yaml", "yml", "xml", "pdf", "rtf", "doc", "docx", "xls", "xlsx",
    "ppt", "pptx", "odt", "ods", "odp", "pages", "numbers", "key", "epub", "zip", "tar", "gz", "tgz", "bz2", "xz", "7z",
    "rar",
];

const DANGEROUS_EXT: &[&str] = &[
    "app", "exe", "msi", "bat", "cmd", "com", "scr", "pif", "ps1", "psm1", "vbs", "vbe", "js", "jse", "mjs", "cjs",
    "jar", "command", "terminal", "tool", "workflow", "action", "applet", "automator", "scpt", "scptd", "pkg", "mpkg",
    "dmg", "appimage", "deb", "rpm", "webloc", "inetloc", "url", "desktop", "lnk", "sh", "bash", "zsh", "fish", "csh",
    "ksh", "py", "pyw", "pyc", "pyo", "rb", "pl", "php", "lua", "tcl", "osa", "apk", "ipa", "xip", "mobileconfig",
    "dll", "sys", "drv", "ocx", "cpl", "hta", "inf", "reg", "vxd",
];

/// A file-system-safe leaf name, the way the desktop names an opened file.
pub fn disk_name(name: &str) -> String {
    let mut clean: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '-'
            } else {
                c
            }
        })
        .collect();
    clean = clean.trim().trim_start_matches('.').to_owned();
    if clean.is_empty() {
        return "file".to_owned();
    }
    if clean.chars().count() > 120 {
        clean = clean.chars().take(120).collect();
    }
    clean
}

fn extension_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_ascii_lowercase(),
        _ => String::new(),
    }
}

pub fn file_safety(disk_name: &str) -> FileSafety {
    let ext = extension_of(disk_name);
    if ext.is_empty() {
        return FileSafety::Unknown;
    }
    if DANGEROUS_EXT.contains(&ext.as_str()) {
        return FileSafety::Dangerous;
    }
    if SAFE_EXT.contains(&ext.as_str()) {
        return FileSafety::Safe;
    }
    FileSafety::Unknown
}

pub fn file_target(account: &AccountKey, attachment: &Attachment) -> FileTarget {
    let disk = disk_name(&attachment.name);
    let clean: String = attachment
        .name
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let name = if clean.trim().is_empty() { disk.clone() } else { clean.trim().to_owned() };
    FileTarget {
        account: account.clone(),
        file: attachment.file.clone(),
        name,
        disk_name: disk.clone(),
        safety: file_safety(&disk),
    }
}

/// Every link and file in a message, in reading order, without duplicates. Links under an
/// unrevealed spoiler and audio/video attachments are left out.
pub fn items_for_message(message: &Message, account: &AccountKey, show_spoilers: bool) -> Vec<OpenItem> {
    if message.deleted || message.call.is_some() {
        return Vec::new();
    }
    let mut items = Vec::new();
    collect_spans(&mut items, &message.text, &message.spans, show_spoilers);
    for preview in &message.previews {
        let label = if !preview.title.is_empty() {
            preview.title.as_str()
        } else if !preview.site.is_empty() {
            preview.site.as_str()
        } else {
            ""
        };
        if let Ok(item) = labeled_link_item(&preview.url, label) {
            push_link(&mut items, item);
        }
    }
    if let Some(card) = &message.card {
        collect_card(&mut items, card, show_spoilers);
    }
    for card in &message.cards {
        collect_card(&mut items, card, show_spoilers);
    }
    for attachment in &message.attachments {
        if attachment.spoiler && !show_spoilers {
            continue;
        }
        if out_of_scope(attachment) {
            continue;
        }
        items.push(OpenItem::File(file_target(account, attachment)));
    }
    items
}

pub fn launch_url(launcher: &mut dyn Launcher, target: &str) -> Result<(), String> {
    ensure_argument(target)?;
    let is_mail = target
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("mailto:"));
    if is_mail {
        if !is_mailto(target) {
            return Err("That is not a link.".to_owned());
        }
    } else if !protocol::link::is_web(target) {
        return Err("Only http, https and mailto links are opened.".to_owned());
    }
    launcher.open(target)
}

/// Empties the directory where opened files were named, once at startup in production.
pub fn clear_opened(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
}

fn named_in(base_dir: &Path, cache_path: &str, disk_name: &str) -> Result<PathBuf, String> {
    let leaf = self::disk_name(disk_name);
    let hash = cache_path
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    let dir = base_dir.join(format!("{hash:016x}"));
    let target = dir.join(&leaf);
    if !target.exists() {
        std::fs::create_dir_all(&dir).map_err(|err| format!("couldn't prepare the file: {err}"))?;
        std::fs::hard_link(cache_path, &target)
            .or_else(|_| std::fs::copy(cache_path, &target).map(drop))
            .map_err(|err| format!("couldn't prepare the file: {err}"))?;
    }
    protocol::quarantine::mark(&target)
        .map_err(|err| format!("couldn't mark the file as downloaded: {err}"))?;
    Ok(target)
}

/// Names the cached file under its own name, marks it as downloaded, then hands its absolute
/// path to the launcher directly.
pub fn launch_file(
    launcher: &mut dyn Launcher,
    base_dir: &Path,
    cache_path: &str,
    disk_name: &str,
) -> Result<String, String> {
    let target = named_in(base_dir, cache_path, disk_name)?;
    let argument = target
        .to_str()
        .ok_or_else(|| "That file's name can't be opened.".to_owned())?;
    ensure_argument(argument)?;
    launcher.open(argument)?;
    Ok(argument.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{CallNote, CallOutcome, MessageKind, Preview, Style};

    struct FakeLauncher {
        calls: Vec<String>,
        fail: bool,
    }

    impl FakeLauncher {
        fn new() -> FakeLauncher {
            FakeLauncher { calls: Vec::new(), fail: false }
        }
    }

    impl Launcher for FakeLauncher {
        fn open(&mut self, argument: &str) -> Result<(), String> {
            self.calls.push(argument.to_owned());
            if self.fail {
                Err("could not open".to_owned())
            } else {
                Ok(())
            }
        }
    }

    fn account() -> AccountKey {
        AccountKey { network: protocol::Network::Discord, account: "1".into() }
    }

    fn span(text: &str, part: &str, style: Style) -> Span {
        let start = text.find(part).unwrap();
        Span { start: start as u32, end: (start + part.len()) as u32, style }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinyclient-tui-open-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn links_accept_only_http_https_and_address_only_mailto() {
        assert_eq!(span_link_item("HTTPS://Example.com/a", "HTTPS://Example.com/a").unwrap().target, "https://example.com/a");
        assert_eq!(labeled_link_item("http://t.me/chat", "chat").unwrap().target, "https://t.me/chat");
        assert_eq!(labeled_link_item("http://telegram.me/chat", "chat").unwrap().target, "https://telegram.me/chat");
        assert_eq!(span_link_item("mailto:a@b.example?subject=Hi&cc=c@d.example", "a@b.example").unwrap().target, "mailto:a@b.example");
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "tg://resolve?domain=x",
            "slack://channel?team=T&id=C",
            "data:text/html,x",
            "ftp://example.com/x",
            "//example.com/x",
            "-https://example.com",
            "mailto:",
            "mailto:a @b.example",
            "https://example.com/a b",
            "https://example.com/\u{0}",
            "",
        ] {
            assert!(span_link_item(bad, bad).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn masked_links_require_the_real_destination_to_be_confirmed() {
        let same = span_link_item("https://example.com/docs", "https://example.com/docs/").unwrap();
        assert!(!same.masked && !same.confirm);
        let bare = span_link_item("https://example.com/docs", "example.com/docs").unwrap();
        assert!(!bare.masked && !bare.confirm, "dropping the scheme still reads as the same address");
        let words = span_link_item("https://example.com/docs", "docs").unwrap();
        assert!(words.masked && words.confirm, "a labelled link is masked");
        let masked = span_link_item("https://evil.example/login", "https://bank.example/login").unwrap();
        assert!(masked.masked && masked.confirm);
        assert_eq!(masked.target, "https://evil.example/login");
        assert_eq!(masked.label, "https://bank.example/login");
        let card = labeled_link_item("https://evil.example/login", "bank.example/login").unwrap();
        assert!(card.masked && card.confirm);
        let action = labeled_link_item("https://example.com/docs", "Read more").unwrap();
        assert!(!action.masked && !action.confirm);
        let lookalike = span_link_item("https://\u{0430}pple.com/", "apple.com").unwrap();
        assert!(lookalike.confirm && lookalike.warning.is_some());
        let userinfo = labeled_link_item("https://user@example.com/", "example").unwrap();
        assert!(userinfo.confirm && userinfo.warning.is_some());
    }

    #[test]
    fn dangerous_and_unknown_file_types_are_never_safe() {
        for safe in ["report.pdf", "photo.PNG", "notes.txt", "archive.tar.gz", "sheet.xlsx"] {
            assert_eq!(file_safety(&disk_name(safe)), FileSafety::Safe, "{safe}");
        }
        for bad in [
            "setup.app",
            "run.command",
            "open.terminal",
            "installer.pkg",
            "image.dmg",
            "shortcut.webloc",
            "place.inetloc",
            "script.sh",
            "program.exe",
            "trick.js",
            "profile.mobileconfig",
        ] {
            assert_eq!(file_safety(&disk_name(bad)), FileSafety::Dangerous, "{bad}");
        }
        for unknown in ["payload", "thing.xyz", "readme.", ".hidden", "video.mp4"] {
            assert_eq!(file_safety(&disk_name(unknown)), FileSafety::Unknown, "{unknown}");
        }
    }

    #[test]
    fn disk_names_are_sanitized_leaves_and_never_option_like_paths() {
        let traversed = disk_name("../../evil.pdf");
        assert!(!traversed.contains('/') && !traversed.contains('\\'), "{traversed}");
        assert!(traversed.ends_with("evil.pdf"), "{traversed}");
        let absolute = disk_name("/tmp/../a b.pdf");
        assert!(!absolute.contains('/') && !absolute.contains('\\'), "{absolute}");
        assert!(absolute.ends_with("a b.pdf"), "{absolute}");
        assert_eq!(disk_name(".."), "file");
        assert_eq!(disk_name("-rf.pdf"), "-rf.pdf");
        let dir = temp_dir("named");
        let source = dir.join("cache");
        std::fs::write(&source, b"hello").unwrap();
        let base = dir.join("opened");
        let mut launcher = FakeLauncher::new();
        let argument = launch_file(&mut launcher, &base, source.to_str().unwrap(), "-rf.pdf").unwrap();
        assert!(argument.starts_with('/'), "{argument}");
        assert!(argument.ends_with("/-rf.pdf"), "{argument}");
        assert!(Path::new(&argument).is_file());
        assert_eq!(std::fs::read(&argument).unwrap(), b"hello");
        assert_eq!(launcher.calls, vec![argument.clone()]);
        assert!(!argument.starts_with('-'));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn launcher_refuses_option_like_arguments() {
        let mut launcher = FakeLauncher::new();
        for bad in ["-https://example.com", "--args", "-R", "", "/tmp/\u{1}"] {
            assert!(ensure_argument(bad).is_err(), "{bad:?}");
        }
        assert!(launch_url(&mut launcher, "-https://example.com").is_err());
        assert!(launch_url(&mut launcher, "file:///etc/passwd").is_err());
        assert!(launcher.calls.is_empty());

        let dir = temp_dir("url");
        let source = dir.join("cache");
        std::fs::write(&source, b"x").unwrap();
        let base = dir.join("opened");
        let argument = launch_file(&mut launcher, &base, source.to_str().unwrap(), "note.pdf").unwrap();
        assert!(argument.ends_with("/note.pdf"), "{argument}");
        assert_eq!(launcher.calls, vec![argument]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn links_and_files_are_collected_in_order_and_deduplicated() {
        let text = "see https://a.example/x and [docs](https://evil.example/y)";
        let mut message = Message::plain("1", "Ada", text, 1, false);
        message.spans = vec![
            span(text, "https://a.example/x", Style::Link { url: "https://a.example/x".into() }),
            span(text, "docs", Style::Link { url: "https://evil.example/y".into() }),
        ];
        let preview = Preview {
            url: "https://a.example/x".into(),
            site: String::new(),
            title: "A".into(),
            description: String::new(),
            image: None,
            duration: 0,
            opens_in_browser: false,
        };
        message.previews = vec![preview];
        let card = Card { title: "Card".into(), title_link: "https://card.example/".into(), ..Card::default() };
        message.card = Some(Box::new(card));
        let mut photo = Attachment::new("photo.png", MediaFile::new("f1", MediaKind::Image));
        photo.spoiler = true;
        message.attachments = vec![
            photo,
            Attachment::new("report.pdf", MediaFile::new("f2", MediaKind::File)),
            Attachment::new("voice.ogg", MediaFile::new("f3", MediaKind::Audio)),
            Attachment::new("clip.mp4", MediaFile::new("f4", MediaKind::Video)),
        ];
        let items = items_for_message(&message, &account(), false);
        assert_eq!(items.len(), 4, "{items:?}");
        assert!(matches!(&items[0], OpenItem::Link(link) if link.target == "https://a.example/x"));
        assert!(matches!(&items[1], OpenItem::Link(link) if link.target == "https://evil.example/y" && link.masked && link.confirm));
        assert!(matches!(&items[2], OpenItem::Link(link) if link.target == "https://card.example/"));
        assert!(matches!(&items[3], OpenItem::File(file) if file.disk_name == "report.pdf"));
        let shown = items_for_message(&message, &account(), true);
        assert_eq!(shown.len(), 5, "the spoiler image appears once spoilers are shown");
        assert!(matches!(&shown.iter().find(|item| matches!(item, OpenItem::File(file) if file.file.id == "f1")), Some(OpenItem::File(_))));
    }

    #[test]
    fn links_under_an_unrevealed_spoiler_are_not_collected() {
        let text = "secret https://secret.example/x";
        let mut message = Message::plain("1", "Ada", text, 1, false);
        let link = span(text, "https://secret.example/x", Style::Link { url: "https://secret.example/x".into() });
        let start = link.start;
        let end = link.end;
        message.spans = vec![link, Span { start, end, style: Style::Spoiler }];
        assert!(items_for_message(&message, &account(), false).is_empty());
        assert_eq!(items_for_message(&message, &account(), true).len(), 1);
    }

    #[test]
    fn calls_and_out_of_scope_media_have_nothing_to_open() {
        let mut call = Message::plain("1", "Ada", "https://example.com", 1, false);
        call.kind = MessageKind::System;
        call.call = Some(CallNote {
            outcome: CallOutcome::Missed,
            caller_id: String::new(),
            seconds: None,
            participants: Vec::new(),
            video: false,
            call_id: None,
        });
        assert!(items_for_message(&call, &account(), true).is_empty());
        let mut voice = Attachment::new("Voice message.ogg", MediaFile::new("a", MediaKind::File));
        voice.waveform = vec![1, 2, 3];
        let mut message = Message::plain("2", "Ada", "", 1, false);
        message.attachments = vec![
            voice,
            Attachment::new("clip.mp4", MediaFile::new("b", MediaKind::Video)),
            Attachment::new("song", MediaFile::new("c", MediaKind::File)),
        ];
        message.attachments[2].mime = "audio/mpeg".into();
        assert!(items_for_message(&message, &account(), true).is_empty());
    }
}
