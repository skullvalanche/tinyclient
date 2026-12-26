//! Files on their way into a message: parsing pasted paths, looking at a file's size and kind
//! off the drawing thread, path completion, per-network limits and the wording of refusals.
//! The rules are copied from `crates/tinyclient/src/gui/composer/attach.rs`.

use crate::app::Msg;
use protocol::{Capabilities, Key, Network, OutgoingFile, ATTACHMENTS_LIMIT};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    File(u64),
    Folder,
    Missing,
}

/// What the disk says about a path. Called only from the attachment worker or tests.
pub fn look(path: &Path) -> Found {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Found::Folder,
        Ok(meta) => Found::File(meta.len()),
        Err(_) => Found::Missing,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chip {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub refused: Option<String>,
}

impl Chip {
    /// What goes on the wire. `None` while it cannot go.
    pub fn outgoing(&self) -> Option<OutgoingFile> {
        if self.refused.is_some() {
            return None;
        }
        Some(OutgoingFile {
            path: self.path.to_string_lossy().into_owned(),
            name: self.name.clone(),
            ..OutgoingFile::default()
        })
    }
}

/// "2.4 MB", "820 KB", "20 MB". Copied from the desktop attach rules.
pub fn size(bytes: u64) -> String {
    const KB: f64 = 1_000.;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        trimmed(b / (KB * KB * KB), "GB")
    } else if b >= KB * KB {
        trimmed(b / (KB * KB), "MB")
    } else if b >= KB {
        format!("{} KB", (b / KB).round() as u64)
    } else {
        format!("{bytes} bytes")
    }
}

fn trimmed(value: f64, unit: &str) -> String {
    if value >= 10. || (value.fract() * 10.).round() == 0. {
        format!("{} {unit}", value.round() as u64)
    } else {
        format!("{value:.1} {unit}")
    }
}

pub fn effective_limit(can: &Capabilities, row_max: u64) -> u64 {
    can.max_file_bytes.max(row_max)
}

pub fn attach_allowed(can: &Capabilities, row_max: u64) -> bool {
    effective_limit(can, row_max) > 0
}

/// Why a path cannot be attached, checked against what the account may send before anything
/// is asked of the network.
pub fn refusal(found: Found, can: &Capabilities, network: Network, row_max: u64) -> Option<String> {
    let name = network.label();
    let limit = effective_limit(can, row_max);
    match found {
        Found::Folder => Some("Folders can't be sent".to_owned()),
        Found::Missing => Some("Not on disk anymore".to_owned()),
        Found::File(_) if limit == 0 => Some(format!("{name} can't take files here")),
        Found::File(bytes) if network == Network::Discord && bytes > limit => {
            Some(format!("Too big for Discord · {} max here", size(limit)))
        }
        Found::File(bytes) if bytes > limit => {
            Some(format!("Too big for {name} · limit {}", size(limit)))
        }
        Found::File(_) => None,
    }
}

fn is_archive(name: &str) -> bool {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        extension.as_str(),
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2"
    )
}

/// Why an archive cannot be staged on a Tiny server that scans uploads.
pub fn archive_reason(network: Network, name: &str, can: &Capabilities) -> Option<String> {
    if network == Network::Tiny && can.file_scan && !can.allow_archives && is_archive(name) {
        Some("This server doesn't take archives.".to_owned())
    } else {
        None
    }
}

/// Most chips in one message: the account's limit, never more than the protocol carries.
pub fn most(can: &Capabilities) -> usize {
    (can.max_files.max(1) as usize).min(ATTACHMENTS_LIMIT)
}

/// The caption when a full tray turned files away.
pub fn overflow_words(network: Network, can: &Capabilities, left: usize) -> String {
    let name = network.label();
    let files = if left == 1 {
        "1 was".to_owned()
    } else {
        format!("{left} were")
    };
    format!(
        "{name} sends up to {} files at once. {files} not added.",
        most(can)
    )
}

pub fn chip_for(id: u64, path: PathBuf, found: Found, can: &Capabilities, network: Network, row_max: u64) -> Chip {
    let name = path.file_name().map_or_else(
        || path.to_string_lossy().into_owned(),
        |name| name.to_string_lossy().into_owned(),
    );
    let bytes = match found {
        Found::File(bytes) => bytes,
        _ => 0,
    };
    let mut refused = refusal(found, can, network, row_max);
    if refused.is_none() {
        refused = archive_reason(network, &name, can);
    }
    Chip {
        id,
        path,
        name,
        bytes,
        refused,
    }
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Expands a leading `~` or `~/` to the home directory. Other tildes are left alone.
pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

/// Splits shell-escaped words: backslash escapes the next character, single and double quotes
/// group words. `None` when a quote is left open or there are no words.
pub fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for ch in text.chars() {
        if escape {
            word.push(ch);
            started = true;
            escape = false;
            continue;
        }
        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    word.push(ch);
                }
                started = true;
            }
            Some('"') => {
                if ch == '"' {
                    quote = None;
                } else if ch == '\\' {
                    escape = true;
                } else {
                    word.push(ch);
                }
                started = true;
            }
            Some(_) => unreachable!(),
            None => match ch {
                '\\' => {
                    escape = true;
                    started = true;
                }
                '\'' | '"' => {
                    quote = Some(ch);
                    started = true;
                }
                c if c.is_whitespace() => {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                c => {
                    word.push(c);
                    started = true;
                }
            },
        }
    }
    if escape {
        word.push('\\');
    }
    if quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    if words.is_empty() {
        None
    } else {
        Some(words)
    }
}

/// Whether pasted text could be one or more paths worth looking at on disk. Ordinary text
/// (with no path marker) is never looked at.
pub fn looks_like_paste(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.starts_with('/')
        || trimmed.starts_with('~')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with('\'')
        || trimmed.starts_with('"')
        || trimmed.starts_with('.')
}

/// A paste to look at: one raw path with spaces, or shell-separated words.
fn inspect_text(text: &str, prompt: bool) -> Vec<(PathBuf, Found)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    // A single path pasted without shell escaping (spaces included) still works.
    let whole = expand_tilde(trimmed);
    let whole_found = look(&whole);
    if whole_found != Found::Missing {
        return vec![(whole, whole_found)];
    }
    let Some(words) = shell_words(trimmed) else {
        return Vec::new();
    };
    let paths: Vec<PathBuf> = words.iter().map(|word| expand_tilde(word)).collect();
    if prompt {
        return paths.into_iter().map(|path| {
            let found = look(&path);
            (path, found)
        }).collect();
    }
    let found: Vec<(PathBuf, Found)> = paths
        .into_iter()
        .map(|path| {
            let found = look(&path);
            (path, found)
        })
        .collect();
    if found.iter().all(|(_, found)| *found != Found::Missing) {
        found
    } else {
        Vec::new()
    }
}

pub fn inspect_pasted(text: &str) -> Vec<(PathBuf, Found)> {
    inspect_text(text, false)
}

pub fn inspect_prompt(input: &str) -> Vec<(PathBuf, Found)> {
    inspect_text(input, true)
}

fn display_candidate(path: &Path, original: &str) -> String {
    let mut shown = path.to_string_lossy().into_owned();
    if original.starts_with('~') {
        if let Some(home) = home_dir() {
            if let Ok(rel) = path.strip_prefix(&home) {
                if rel.as_os_str().is_empty() {
                    shown = "~".to_owned();
                } else {
                    shown = format!("~/{}", rel.display());
                }
            }
        }
    }
    shown
}

/// Lists the directory matching `input`, preserving a leading `~` in the candidates.
/// Returns the completed input (a lone match or the common prefix) and the candidate paths.
pub fn complete_path(input: &str) -> (String, Vec<String>) {
    let raw = input;
    let trimmed = raw.trim_end();
    let expanded = expand_tilde(trimmed);
    let base = if trimmed.is_empty() {
        home_dir().or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("."))
    } else {
        expanded.clone()
    };
    if !trimmed.is_empty() && trimmed.ends_with('/') {
        return list_dir(&base, "", raw);
    }
    if base.is_dir() {
        let mut with_slash = trimmed.to_owned();
        if !with_slash.ends_with('/') {
            with_slash.push('/');
        }
        return (with_slash, Vec::new());
    }
    let dir = base.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    let prefix = base
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    list_dir(&dir, &prefix, raw)
}

fn list_dir(dir: &Path, prefix: &str, original: &str) -> (String, Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (original.to_owned(), Vec::new());
    };
    let mut candidates: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(prefix) {
            continue;
        }
        if name.starts_with('.') && !prefix.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let mut shown = display_candidate(&path, original);
        if path.is_dir() && !shown.ends_with('/') {
            shown.push('/');
        }
        if !candidates.contains(&shown) {
            candidates.push(shown);
        }
    }
    candidates.sort();
    if candidates.is_empty() {
        return (original.to_owned(), Vec::new());
    }
    if candidates.len() == 1 {
        return (candidates[0].clone(), candidates);
    }
    let common = common_prefix(&candidates);
    let completed = if common.len() > original.len() && common.len() >= candidates[0].len().min(original.len()) {
        common
    } else {
        original.to_owned()
    };
    (completed, candidates)
}

fn common_prefix(items: &[String]) -> String {
    let mut chars: Vec<char> = items[0].chars().collect();
    for item in &items[1..] {
        let other: Vec<char> = item.chars().collect();
        let mut len = 0;
        while len < chars.len() && len < other.len() && chars[len] == other[len] {
            len += 1;
        }
        chars.truncate(len);
    }
    chars.into_iter().collect()
}

#[derive(Debug)]
pub enum Job {
    InspectPaste {
        target: Key,
        text: String,
    },
    InspectPrompt {
        id: u64,
        target: Key,
        input: String,
    },
    Complete {
        id: u64,
        target: Key,
        input: String,
    },
}

#[derive(Debug)]
pub enum Event {
    PasteInspected {
        target: Key,
        text: String,
        found: Vec<(PathBuf, Found)>,
    },
    PromptInspected {
        id: u64,
        target: Key,
        found: Vec<(PathBuf, Found)>,
    },
    Completed {
        id: u64,
        target: Key,
        completed: String,
        candidates: Vec<String>,
    },
}

impl Job {
    /// Does the disk work off the drawing thread and returns the event to send back.
    pub fn run(self) -> Event {
        match self {
            Job::InspectPaste { target, text } => {
                let found = inspect_pasted(&text);
                Event::PasteInspected {
                    target,
                    text,
                    found,
                }
            }
            Job::InspectPrompt { id, target, input } => {
                let found = inspect_prompt(&input);
                Event::PromptInspected { id, target, found }
            }
            Job::Complete { id, target, input } => {
                let (completed, candidates) = complete_path(&input);
                Event::Completed {
                    id,
                    target,
                    completed,
                    candidates,
                }
            }
        }
    }
}

/// The one attachment worker: jobs run in order and answers come back as `Msg::Attach`.
pub fn spawn_worker(events: Sender<Msg>) -> Sender<Job> {
    let (tx, rx) = std::sync::mpsc::channel::<Job>();
    let _ = std::thread::Builder::new()
        .name("tinyclient-tui-attach".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                let event = job.run();
                if events.send(Msg::Attach(event)).is_err() {
                    break;
                }
            }
        });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tinyclient-tui-attach-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn size_wording_matches_the_desktop() {
        assert_eq!(size(820), "820 bytes");
        assert_eq!(size(2_400), "2 KB");
        assert_eq!(size(2_400_000), "2.4 MB");
        assert_eq!(size(20_000_000), "20 MB");
        assert_eq!(size(1_500_000_000), "1.5 GB");
    }

    #[test]
    fn refusals_follow_the_desktops_limits_and_tiny_archives() {
        let discord = Capabilities {
            max_file_bytes: 20_000_000,
            max_files: 10,
            ..Capabilities::default()
        };
        assert_eq!(
            refusal(Found::Folder, &discord, Network::Discord, 0).as_deref(),
            Some("Folders can't be sent")
        );
        assert_eq!(
            refusal(Found::Missing, &discord, Network::Discord, 0).as_deref(),
            Some("Not on disk anymore")
        );
        assert_eq!(
            refusal(Found::File(84_000_000), &discord, Network::Discord, 0).as_deref(),
            Some("Too big for Discord · 20 MB max here")
        );
        assert_eq!(
            refusal(Found::File(21_000_000), &discord, Network::Slack, 0).as_deref(),
            Some("Too big for Slack · limit 20 MB")
        );
        assert!(refusal(Found::File(20_000_000), &discord, Network::Discord, 0).is_none());
        let none = Capabilities::default();
        assert_eq!(
            refusal(Found::File(1), &none, Network::Teams, 0).as_deref(),
            Some("Teams can't take files here")
        );
        // A per-conversation limit override raises the account's cap.
        assert!(refusal(Found::File(25_000_000), &discord, Network::Discord, 50_000_000).is_none());
        let scanning = Capabilities {
            max_file_bytes: 8 << 20,
            max_files: 10,
            file_scan: true,
            allow_archives: false,
            ..Capabilities::default()
        };
        assert_eq!(
            archive_reason(Network::Tiny, "mods.zip", &scanning).as_deref(),
            Some("This server doesn't take archives.")
        );
        assert!(archive_reason(Network::Tiny, "mods.zip", &discord).is_none());
        assert_eq!(most(&Capabilities { max_files: 0, ..discord }), 1);
        assert_eq!(
            overflow_words(Network::Discord, &Capabilities { max_files: 3, ..discord }, 2),
            "Discord sends up to 3 files at once. 2 were not added."
        );
    }

    #[test]
    fn shell_pasts_parse_dragged_paths_and_ordinary_text_is_not_a_path() {
        assert!(looks_like_paste("/tmp/a.png"));
        assert!(looks_like_paste("~/a.png"));
        assert!(looks_like_paste("'/tmp/a b.png' '/tmp/c.png'"));
        assert!(!looks_like_paste("hello world"));
        assert!(!looks_like_paste("a.png"));
        assert_eq!(
            shell_words("'/tmp/a b' /tmp/c\\ d").unwrap(),
            vec!["/tmp/a b", "/tmp/c d"]
        );
        assert_eq!(shell_words("a \"b c\" d").unwrap(), vec!["a", "b c", "d"]);
        assert!(shell_words("'unterminated").is_none());

        let dir = temp_dir("parse");
        let file = dir.join("a b.txt");
        std::fs::write(&file, b"hello").unwrap();
        let quoted = format!("'{}'", file.display());
        let found = inspect_pasted(&quoted);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, Found::File(5));
        // Unescaped path with a space also works as one path.
        let spaced = format!("{}", file.display());
        assert_eq!(inspect_pasted(&spaced)[0].1, Found::File(5));
        // Ordinary text that is not a file path stays text.
        assert!(inspect_pasted("not a file").is_empty());
        assert!(inspect_pasted("missing-path/foo.txt").is_empty());
        // Several dragged paths are one attachment list.
        let other = dir.join("c.txt");
        std::fs::write(&other, b"xy").unwrap();
        let both = format!("'/tmp/no such' '{}'", other.display());
        assert!(inspect_pasted(&both).is_empty(), "one missing means the paste stays text");
        let both = format!("'{}' '{}'", file.display(), other.display());
        let found = inspect_pasted(&both);
        assert_eq!(found.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn completion_expands_tilde_lists_matches_and_completes_common_prefix() {
        if let Some(home) = home_dir() {
            assert_eq!(expand_tilde("~/a"), home.join("a"));
            assert_eq!(complete_path("~").0, "~/");
            let (_, candidates) = complete_path("~/");
            assert!(candidates.iter().all(|candidate| candidate.starts_with("~/")));
        }
        let dir = temp_dir("complete");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("alpha.txt"), b"a").unwrap();
        std::fs::write(dir.join("alpine.txt"), b"b").unwrap();
        let input = format!("{}/al", dir.display());
        let (completed, candidates) = complete_path(&input);
        assert!(completed.ends_with("/alp"), "{completed}");
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|c| c.contains("alp")));
        let input = format!("{}/alpha.txt", dir.display());
        let (completed, candidates) = complete_path(&input);
        assert_eq!(completed, input);
        assert_eq!(candidates, vec![input.clone()]);
        // A directory gets a trailing slash.
        let input = format!("{}/sub", dir.display());
        let (completed, _) = complete_path(&input);
        assert_eq!(completed, format!("{}/sub/", dir.display()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
