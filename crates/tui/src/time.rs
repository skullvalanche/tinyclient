//! Local clocks and day labels.
//!
//! Copied from `crates/tinyclient/src/gui/time.rs` (the local clock and style) and
//! `crates/tinyclient/src/gui/conversation/when.rs` (the day divider words). The GUI's longer
//! date and tooltip forms are left behind until a pane needs them.

use std::sync::atomic::{AtomicU8, Ordering};

/// A local moment, broken down. Months and weekdays count from 0 (January, Sunday); years are
/// full (2026).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Local {
    pub year: i32,
    pub day_of_year: i32,
    pub month: usize,
    pub day: i32,
    pub weekday: usize,
    pub hour: i32,
    pub minute: i32,
}

pub fn local(unix: i64) -> Local {
    let seconds = unix as libc::time_t;
    let tm = broken_down_local(seconds);
    Local {
        year: 1900 + tm.tm_year,
        day_of_year: tm.tm_yday,
        month: tm.tm_mon as usize,
        day: tm.tm_mday,
        weekday: tm.tm_wday as usize,
        hour: tm.tm_hour,
        minute: tm.tm_min,
    }
}

pub(super) fn broken_down_local(seconds: libc::time_t) -> libc::tm {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: `localtime_r` / `localtime_s` write a full `tm` into the buffer we own.
    unsafe {
        #[cfg(unix)]
        {
            libc::localtime_r(&seconds, &mut tm);
        }
        #[cfg(windows)]
        {
            libc::localtime_s(&mut tm, &seconds);
        }
    }
    tm
}

const MONTHS_LONG: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
    "December",
];
const WEEKDAYS_LONG: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// How the machine writes the time: 12- or 24-hour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub hour24: bool,
}

// 0: not read yet (12-hour, as in the US); then 1 for 12-hour, 2 for 24-hour.
static STYLE: AtomicU8 = AtomicU8::new(0);

pub fn style() -> Style {
    Style {
        hour24: STYLE.load(Ordering::Relaxed) == 2,
    }
}

fn set_style(style: Style) {
    STYLE.store(if style.hour24 { 2 } else { 1 }, Ordering::Relaxed);
}

/// The style for a locale such as `en_US` or `de_DE`, with System Settings' 12/24-hour
/// override (`Some(true)` forces 24-hour).
pub fn style_for(locale: &str, force24: Option<bool>) -> Style {
    // `en_US.UTF-8@euro`: the encoding and the modifier are not part of the region.
    let named = locale.split(['.', '@']).next().unwrap_or("");
    let region = named.split(['_', '-']).nth(1).unwrap_or("");
    // Regions whose clocks read 12-hour by default.
    const TWELVE: [&str; 12] = ["US", "CA", "AU", "NZ", "IN", "PH", "PK", "BD", "EG", "SA", "MY", "CO"];
    let twelve = TWELVE.contains(&region) || region.is_empty();
    Style {
        hour24: force24.unwrap_or(!twelve),
    }
}

fn platform_clock() -> Style {
    #[cfg(target_os = "macos")]
    {
        let read = |key: &str| {
            std::process::Command::new("/usr/bin/defaults")
                .args(["read", "-g", key])
                .stderr(std::process::Stdio::null())
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        };
        let locale = read("AppleLocale").unwrap_or_default();
        let force = match (
            read("AppleICUForce24HourTime").as_deref(),
            read("AppleICUForce12HourTime").as_deref(),
        ) {
            (Some("1"), _) => Some(true),
            (_, Some("1")) => Some(false),
            _ => None,
        };
        return style_for(&locale, force);
    }
    #[cfg(windows)]
    {
        return windows_clock();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let locale = std::env::var("LC_TIME")
            .or_else(|_| std::env::var("LC_ALL"))
            .or_else(|_| std::env::var("LANG"))
            .unwrap_or_default();
        return style_for(&locale, None);
    }
    #[allow(unreachable_code)]
    style_for("", None)
}

#[cfg(windows)]
fn windows_clock() -> Style {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocaleInfoW(locale: u32, kind: u32, buf: *mut u16, size: i32) -> i32;
    }
    fn info(kind: u32) -> Option<String> {
        let mut buf = [0u16; 85];
        // SAFETY: the buffer is writable and its length is passed. 0x400 is LOCALE_USER_DEFAULT.
        let count = unsafe { GetLocaleInfoW(0x400, kind, buf.as_mut_ptr(), buf.len() as i32) };
        if count <= 1 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..count as usize - 1]))
    }
    // 0x23 LOCALE_ITIME. The name is `user_locale_name` (0x5c LOCALE_SNAME).
    let mut buf = [0u16; 85];
    // SAFETY: the buffer is writable and its length is passed.
    let count = unsafe { GetLocaleInfoW(0x400, 0x5c, buf.as_mut_ptr(), buf.len() as i32) };
    let locale = if count <= 1 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..count as usize - 1])
    };
    let force = match info(0x23).as_deref() {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    };
    style_for(&locale.replace('-', "_"), force)
}

/// Reads the machine's clock preference once before the event loop starts.
pub fn init() {
    set_style(platform_clock());
}

fn clock_in(t: Local, style: Style) -> String {
    if style.hour24 {
        return format!("{:02}:{:02}", t.hour, t.minute);
    }
    let (hour, half) = match t.hour {
        0 => (12, "AM"),
        1..=11 => (t.hour, "AM"),
        12 => (12, "PM"),
        _ => (t.hour - 12, "PM"),
    };
    format!("{hour}:{:02} {half}", t.minute)
}

/// `10:37 PM` or `22:37`: a message's time, whatever its age.
pub fn clock(unix: i64) -> String {
    clock_in(local(unix), style())
}

/// A local calendar day: year, day of the year, month from 0, day of the month, weekday from
/// Sunday.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Day {
    pub year: i32,
    pub of_year: i32,
    pub month: usize,
    pub of_month: i32,
    pub weekday: usize,
}

pub fn local_day(unix: i64) -> Day {
    let t = local(unix);
    Day {
        year: t.year,
        of_year: t.day_of_year,
        month: t.month,
        of_month: t.day,
        weekday: t.weekday,
    }
}

/// `Today`, `Yesterday`, or `Monday, October 12`. The year is added once it is not this one.
pub fn day_words(today: Day, yesterday: Day, day: Day) -> String {
    let same = |a: Day, b: Day| (a.year, a.of_year) == (b.year, b.of_year);
    if same(today, day) {
        return "Today".to_owned();
    }
    if same(yesterday, day) {
        return "Yesterday".to_owned();
    }
    let words = format!(
        "{}, {} {}",
        WEEKDAYS_LONG[day.weekday % 7],
        MONTHS_LONG[day.month % 12],
        day.of_month
    );
    if day.year == today.year {
        words
    } else {
        format!("{words}, {}", day.year)
    }
}

pub fn day_label(now: i64, unix: i64) -> String {
    day_words(local_day(now), local_day(now - 86_400), local_day(unix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: i32, day_of_year: i32, month: usize, day: i32, weekday: usize, hour: i32, minute: i32) -> Local {
        Local { year, day_of_year, month, day, weekday, hour, minute }
    }

    #[test]
    fn clocks_follow_the_style() {
        let moment = at(2026, 0, 0, 1, 4, 0, 5);
        assert_eq!(clock_in(moment, Style { hour24: false }), "12:05 AM");
        assert_eq!(clock_in(at(2026, 0, 0, 1, 4, 12, 0), Style { hour24: false }), "12:00 PM");
        assert_eq!(clock_in(at(2026, 0, 0, 1, 4, 7, 9), Style { hour24: true }), "07:09");
    }

    #[test]
    fn styles_follow_the_region() {
        assert_eq!(style_for("en_US", None), Style { hour24: false });
        assert_eq!(style_for("de_DE", None), Style { hour24: true });
        assert_eq!(style_for("en_US", Some(true)), Style { hour24: true });
    }

    #[test]
    fn day_words_spell_out_today_yesterday_and_the_date() {
        let day = |year, of_year, month, of_month, weekday| Day { year, of_year, month, of_month, weekday };
        let today = day(2026, 285, 9, 13, 2);
        let yesterday = day(2026, 284, 9, 12, 1);
        assert_eq!(day_words(today, yesterday, today), "Today");
        assert_eq!(day_words(today, yesterday, yesterday), "Yesterday");
        assert_eq!(day_words(today, yesterday, day(2026, 283, 9, 11, 0)), "Sunday, October 11");
        assert_eq!(day_words(today, yesterday, day(2025, 285, 9, 13, 1)), "Monday, October 13, 2025");
    }

    #[test]
    fn a_real_earlier_year_timestamp_formats_with_its_real_year() {
        // 2022-03-02 12:00:00 UTC, the date from the Mattermost screenshot. The local timezone
        // can move the day by a few hours but not the year.
        let earlier = 1_646_222_400;
        // 2026-12-26 12:00:00 UTC.
        let now = 1_798_286_400;
        assert_eq!(local(earlier).year, 2022);
        let label = day_label(now, earlier);
        assert!(label.ends_with(", 2022"), "{label}");
        assert!(!label.contains("3922") && !label.contains("1922"), "{label}");
        let direct = day_words(local_day(now), local_day(now - 86_400), local_day(earlier));
        assert_eq!(direct, label);
    }
}
