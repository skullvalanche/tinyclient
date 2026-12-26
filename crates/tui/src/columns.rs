//! Saved column widths: the middle conversation list and the thread pane. The `networks` field
//! is kept so files written while the left rail existed still load and new files stay readable;
//! the rail is now a one-row bar across the top and its old width goes to the message column.
//! The widths are a user preference, clamped for the current terminal width when drawing so
//! shrinking the window never overwrites what was chosen. The file is tiny and lives in
//! `protocol::support_dir`.

use std::path::{Path, PathBuf};

/// Smallest usable widths. The message pane needs room for wrapped text and images.
/// `NETWORKS_MIN` and `NETWORKS_DEFAULT` only validate and write the legacy saved value.
pub const NETWORKS_MIN: u16 = 8;
pub const CONVERSATIONS_MIN: u16 = 12;
pub const MESSAGES_MIN: u16 = 20;
pub const THREAD_MIN: u16 = 20;
pub const NETWORKS_DEFAULT: u16 = 14;
pub const CONVERSATIONS_DEFAULT: u16 = 32;
pub const THREAD_DEFAULT: u16 = 44;
/// Anything larger than this in the file is treated as a bad file, not a layout.
const FILE_MAX: u16 = 400;
const FILE_NAME: &str = "tui-layout";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Columns {
    pub networks: u16,
    pub conversations: u16,
    pub thread: u16,
}

impl Default for Columns {
    fn default() -> Self {
        Columns {
            networks: NETWORKS_DEFAULT,
            conversations: CONVERSATIONS_DEFAULT,
            thread: THREAD_DEFAULT,
        }
    }
}

impl Columns {
    #[allow(dead_code)]
    pub fn new(networks: u16, conversations: u16) -> Columns {
        Columns {
            networks,
            conversations,
            thread: THREAD_DEFAULT,
        }
    }

    #[allow(dead_code)]
    pub fn with_thread(networks: u16, conversations: u16, thread: u16) -> Columns {
        Columns {
            networks,
            conversations,
            thread,
        }
    }
}

/// Clamps the preference to the terminal: both columns keep their minimum and the message pane
/// gets whatever is left (at least [`MESSAGES_MIN`] whenever the terminal is wide enough). The
/// saved `networks` width is ignored so the space the left rail freed goes to the message column.
/// The saved preference is not modified.
pub fn widths(terminal_width: u16, columns: Columns) -> (u16, u16) {
    let minimum_total = CONVERSATIONS_MIN + MESSAGES_MIN;
    if terminal_width < minimum_total {
        let conversations = CONVERSATIONS_MIN.min(terminal_width);
        let messages = terminal_width.saturating_sub(conversations);
        return (conversations, messages);
    }
    let max_conversations = terminal_width - MESSAGES_MIN;
    let conversations = columns.conversations.clamp(CONVERSATIONS_MIN, max_conversations);
    let messages = terminal_width - conversations;
    (conversations, messages)
}

/// Splits the right-hand area between the conversation and the thread pane. When there is not
/// room for both at their minimum widths the thread takes the conversation pane's place.
pub fn thread_split(right_width: u16, columns: Columns) -> (u16, u16, bool) {
    if right_width < MESSAGES_MIN.saturating_mul(2) {
        return (0, right_width, true);
    }
    let max_thread = right_width - MESSAGES_MIN;
    let thread = columns.thread.clamp(THREAD_MIN, max_thread);
    let conversation = right_width - thread;
    (conversation, thread, false)
}

pub fn parse(text: &str) -> Option<Columns> {
    let mut networks = None;
    let mut conversations = None;
    let mut thread = None;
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
            "thread" if thread.is_none() => {
                if !(THREAD_MIN..=FILE_MAX).contains(&number) {
                    return None;
                }
                thread = Some(number);
            }
            _ => return None,
        }
    }
    Some(Columns {
        networks: networks?,
        conversations: conversations?,
        thread: thread.unwrap_or(THREAD_DEFAULT),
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
    std::fs::write(
        &temp,
        format!(
            "networks {}\nconversations {}\nthread {}\n",
            columns.networks, columns.conversations, columns.thread
        ),
    )?;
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
        let wanted = Columns::with_thread(19, 27, 38);
        save_to(&path, wanted).unwrap();
        assert_eq!(load_from(&path), wanted);
        let dir = path.parent().unwrap();
        assert_eq!(file_path_in(dir), path);
        assert!(std::fs::metadata(&path).unwrap().len() < 64);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn old_layout_files_get_the_default_thread_width_and_thread_splits_clamp() {
        assert_eq!(
            parse("networks 19\nconversations 27\n").unwrap(),
            Columns::with_thread(19, 27, THREAD_DEFAULT)
        );
        assert_eq!(thread_split(100, Columns::with_thread(14, 32, 44)), (56, 44, false));
        assert_eq!(thread_split(100, Columns::with_thread(14, 32, 500)), (20, 80, false));
        assert_eq!(thread_split(100, Columns::with_thread(14, 32, 2)), (80, 20, false));
        assert_eq!(thread_split(39, Columns::with_thread(14, 32, 44)), (0, 39, true));
    }

    #[test]
    fn a_current_file_with_a_networks_width_still_loads_and_frees_that_width() {
        let old = parse("networks 30\nconversations 50\nthread 44\n").unwrap();
        assert_eq!(old, Columns::with_thread(30, 50, 44));
        // The old networks width is not drawn; the message column gets it.
        assert_eq!(widths(120, old), (50, 70));
        assert_eq!(widths(120, Columns::default()), (32, 88));
    }

    #[test]
    fn clamping_keeps_every_column_usable_without_changing_the_preference() {
        let wide = Columns::new(30, 50);
        assert_eq!(widths(120, wide), (50, 70));
        assert_eq!(wide, Columns::new(30, 50));
        // Shrinking clamps for drawing only.
        let (conv, msg) = widths(60, wide);
        assert_eq!((conv, msg), (40, 20));
        assert_eq!(wide, Columns::new(30, 50));
        let (conv, msg) = widths(48, Columns::default());
        assert!(conv >= CONVERSATIONS_MIN && msg >= MESSAGES_MIN);
        assert_eq!(conv + msg, 48);
        for width in 32..=200u16 {
            let (conv, msg) = widths(width, Columns::new(5, 500));
            assert!(conv >= CONVERSATIONS_MIN && msg >= MESSAGES_MIN);
            assert_eq!(conv + msg, width);
        }
    }
}
