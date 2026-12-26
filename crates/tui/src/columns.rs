//! Saved column widths: the Networks rail and the middle conversation list. The widths are a
//! user preference, clamped for the current terminal width when drawing so shrinking the
//! window never overwrites what was chosen. The file is tiny and lives in `protocol::support_dir`.

use std::path::{Path, PathBuf};

/// Smallest usable widths. The message pane needs room for wrapped text and images.
pub const NETWORKS_MIN: u16 = 8;
pub const CONVERSATIONS_MIN: u16 = 12;
pub const MESSAGES_MIN: u16 = 20;
pub const NETWORKS_DEFAULT: u16 = 14;
pub const CONVERSATIONS_DEFAULT: u16 = 32;
/// Anything larger than this in the file is treated as a bad file, not a layout.
const FILE_MAX: u16 = 400;
const FILE_NAME: &str = "tui-layout";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Columns {
    pub networks: u16,
    pub conversations: u16,
}

impl Default for Columns {
    fn default() -> Self {
        Columns {
            networks: NETWORKS_DEFAULT,
            conversations: CONVERSATIONS_DEFAULT,
        }
    }
}

impl Columns {
    #[allow(dead_code)]
    pub fn new(networks: u16, conversations: u16) -> Columns {
        Columns {
            networks,
            conversations,
        }
    }
}

/// Clamps the preference to the terminal: each column keeps its minimum and the message pane gets
/// whatever is left (at least [`MESSAGES_MIN`] whenever the terminal is wide enough). The saved
/// preference is not modified.
pub fn widths(terminal_width: u16, columns: Columns) -> (u16, u16, u16) {
    let minimum_total = NETWORKS_MIN + CONVERSATIONS_MIN + MESSAGES_MIN;
    if terminal_width < minimum_total {
        let networks = NETWORKS_MIN.min(terminal_width);
        let conversations = CONVERSATIONS_MIN.min(terminal_width.saturating_sub(networks));
        let messages = terminal_width.saturating_sub(networks + conversations);
        return (networks, conversations, messages);
    }
    let max_networks = terminal_width - CONVERSATIONS_MIN - MESSAGES_MIN;
    let networks = columns.networks.clamp(NETWORKS_MIN, max_networks);
    let max_conversations = terminal_width - networks - MESSAGES_MIN;
    let conversations = columns.conversations.clamp(CONVERSATIONS_MIN, max_conversations);
    let messages = terminal_width - networks - conversations;
    (networks, conversations, messages)
}

pub fn parse(text: &str) -> Option<Columns> {
    let mut networks = None;
    let mut conversations = None;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next()?;
        let value = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let number: u16 = value.parse().ok()?;
        match key {
            "networks" if networks.is_none() => {
                if !(NETWORKS_MIN..=FILE_MAX).contains(&number) {
                    return None;
                }
                networks = Some(number);
            }
            "conversations" if conversations.is_none() => {
                if !(CONVERSATIONS_MIN..=FILE_MAX).contains(&number) {
                    return None;
                }
                conversations = Some(number);
            }
            _ => return None,
        }
    }
    Some(Columns {
        networks: networks?,
        conversations: conversations?,
    })
}

pub fn file_path_in(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

pub fn load_from(path: &Path) -> Columns {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).unwrap_or_default(),
        Err(_) => Columns::default(),
    }
}

pub fn save_to(path: &Path, columns: Columns) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("tmp");
    std::fs::write(&temp, format!("networks {}\nconversations {}\n", columns.networks, columns.conversations))?;
    std::fs::rename(&temp, path)
}

/// Loads the saved widths from this run's support directory; missing or bad means defaults.
pub fn load() -> Columns {
    load_from(&file_path_in(&protocol::support_dir()))
}

pub fn save(columns: Columns) {
    let _ = save_to(&file_path_in(&protocol::support_dir()), columns);
}

/// Reads the file on a worker thread so startup does not do file IO on the loop thread.
pub fn load_off_thread() -> Columns {
    std::thread::Builder::new()
        .name("tinyclient-tui-layout-load".into())
        .spawn(load)
        .ok()
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default()
}

/// Writes the file on a worker thread when a drag ends.
pub fn save_off_thread(columns: Columns) {
    let _ = std::thread::Builder::new()
        .name("tinyclient-tui-layout-save".into())
        .spawn(move || save(columns));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_file(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        std::env::temp_dir().join(format!(
            "tinyclient-tui-layout-test-{}-{stamp}/tui-layout",
            name
        ))
    }

    #[test]
    fn missing_and_bad_files_mean_defaults() {
        let path = temp_file("bad");
        assert_eq!(load_from(&path), Columns::default());
        for text in [
            "networks x\nconversations 20\n",
            "networks 2\nconversations 20\n",
            "networks 12\nconversations 3\n",
            "networks 12\n",
            "networks 12\nconversations 20\nextra 1\n",
            "networks 12\nnetworks 13\n",
            "",
            "garbage",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "networks nope\nconversations 20\n").unwrap();
        assert_eq!(load_from(&path), Columns::default());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn widths_round_trip_through_a_small_file_in_the_given_directory() {
        let path = temp_file("roundtrip");
        let wanted = Columns::new(19, 27);
        save_to(&path, wanted).unwrap();
        assert_eq!(load_from(&path), wanted);
        let dir = path.parent().unwrap();
        assert_eq!(file_path_in(dir), path);
        assert!(std::fs::metadata(&path).unwrap().len() < 64);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn clamping_keeps_every_column_usable_without_changing_the_preference() {
        let wide = Columns::new(30, 50);
        assert_eq!(widths(120, wide), (30, 50, 40));
        assert_eq!(wide, Columns::new(30, 50));
        // Shrinking clamps for drawing only.
        let (net, conv, msg) = widths(60, wide);
        assert_eq!((net, conv, msg), (28, 12, 20));
        assert_eq!(wide, Columns::new(30, 50));
        let (net, conv, msg) = widths(48, Columns::default());
        assert!(net >= NETWORKS_MIN && conv >= CONVERSATIONS_MIN && msg >= MESSAGES_MIN);
        assert_eq!(net + conv + msg, 48);
        for width in 48..=200u16 {
            let (net, conv, msg) = widths(width, Columns::new(5, 500));
            assert!(net >= NETWORKS_MIN && conv >= CONVERSATIONS_MIN && msg >= MESSAGES_MIN);
            assert_eq!(net + conv + msg, width);
        }
    }
}
