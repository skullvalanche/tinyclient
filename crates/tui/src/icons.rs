//! The mark that stands for each network: a distinct shape or, with a Nerd Font, its logo, so
//! that colour is never the only thing telling two networks apart.

use protocol::Network;
use ratatui::style::Color;

/// The Okabe-Ito colours, chosen to stay apart with colour blindness.
pub fn color(network: Network) -> Color {
    match network {
        Network::Discord => Color::Rgb(0xE6, 0x9F, 0x00),
        Network::Slack => Color::Rgb(0xCC, 0x79, 0xA7),
        Network::Tiny => Color::Rgb(0xF0, 0xE4, 0x42),
        Network::Mattermost => Color::Rgb(0x56, 0xB4, 0xE9),
        Network::Telegram => Color::Rgb(0x00, 0x9E, 0x73),
        Network::Teams => Color::Rgb(0x00, 0x72, 0xB2),
        Network::Signal => Color::Rgb(0xD5, 0x5E, 0x00),
        Network::Messages => Color::Rgb(0xBB, 0xBB, 0xBB),
    }
}

/// Nerd Fonts has no Mattermost or Tiny logo, and its "signal" glyphs are reception bars.
pub fn mark(network: Network, nerd: bool) -> &'static str {
    match (network, nerd) {
        (Network::Discord, true) => "\u{F066F}",
        (Network::Slack, true) => "\u{F04B1}",
        (Network::Teams, true) => "\u{F02BB}",
        (Network::Telegram, true) => "\u{F2C6}",
        (Network::Messages, true) => "\u{F179}",
        (Network::Discord, false) => "▲",
        (Network::Slack, false) => "■",
        (Network::Teams, false) => "✚",
        (Network::Telegram, false) => "▼",
        (Network::Messages, false) => "◈",
        (Network::Tiny, _) => "★",
        (Network::Mattermost, _) => "◆",
        (Network::Signal, _) => "◉",
    }
}

/// Whether to draw logos. A terminal cannot be asked what its font holds, so this goes by the
/// name of the iTerm2 profile's font; `TINYCLIENT_ICONS=nerd` or `shapes` overrides it.
pub fn detect_nerd_font() -> bool {
    match std::env::var("TINYCLIENT_ICONS").as_deref() {
        Ok("nerd") => true,
        Ok("shapes") => false,
        _ => iterm_font().is_some_and(|font| is_nerd_font(&font)),
    }
}

fn iterm_font() -> Option<String> {
    let profile = std::env::var("ITERM_PROFILE").ok()?;
    let plist = std::path::PathBuf::from(std::env::var_os("HOME")?)
        .join("Library/Preferences/com.googlecode.iterm2.plist");
    let read = |key: String| {
        let out = std::process::Command::new("/usr/libexec/PlistBuddy")
            .arg("-c")
            .arg(format!("Print {key}"))
            .arg(&plist)
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    for index in 0.. {
        if read(format!(":'New Bookmarks':{index}:Name"))? == profile {
            return read(format!(":'New Bookmarks':{index}:'Normal Font'"));
        }
    }
    None
}

/// iTerm2 stores a PostScript name and size, such as `MesloLGS-NF-Regular 14`.
fn is_nerd_font(font: &str) -> bool {
    font.split(['-', ' ']).any(|part| {
        part.contains("Nerd") || ["NF", "NFM", "NFP"].iter().any(|end| part.ends_with(end))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nerd_fonts_are_known_by_name() {
        assert!(is_nerd_font("MesloLGS-NF-Regular 14"));
        assert!(is_nerd_font("FantasqueSansMNFM-Regular 12"));
        assert!(is_nerd_font("JetBrainsMonoNerdFont-Regular 13"));
        assert!(!is_nerd_font("Monaco 12"));
        assert!(!is_nerd_font("Menlo-Regular 12"));
    }

    #[test]
    fn every_network_has_its_own_mark() {
        for nerd in [false, true] {
            let marks: std::collections::HashSet<_> =
                Network::ALL.iter().map(|network| mark(*network, nerd)).collect();
            assert_eq!(marks.len(), Network::ALL.len());
        }
    }
}
