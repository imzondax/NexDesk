// NexDesk, ZNDX Software
//! "Last used" in words, in the user's time zone.
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};
use windows::core::{HSTRING, PCWSTR};

const TICKS_PER_SECOND: i64 = 10_000_000;
const UNIX_EPOCH_SECONDS: i64 = 11_644_473_600;

fn local(unix: i64) -> SYSTEMTIME {
    let ticks = (unix + UNIX_EPOCH_SECONDS) * TICKS_PER_SECOND;
    let time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: all pointers are to live local variables. A failure leaves an empty date.
    unsafe {
        let _ = FileTimeToSystemTime(&time, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
    }
    local
}

fn day_number(time: &SYSTEMTIME) -> i64 {
    let mut ticks = FILETIME::default();
    // SAFETY: both pointers are valid.
    let _ = unsafe { SystemTimeToFileTime(time, &mut ticks) };
    ((i64::from(ticks.dwHighDateTime) << 32) | i64::from(ticks.dwLowDateTime))
        / (TICKS_PER_SECOND * 86_400)
}

/// Calendar days since `used`, in local time.
pub fn days_ago(used: i64, now: i64) -> i64 {
    day_number(&local(now)) - day_number(&local(used))
}

pub fn clock(used: i64) -> String {
    let time = local(used);
    format!("{:02}:{:02}", time.wHour, time.wMinute)
}

/// The date and time for the name of a file, which sorts by time.
pub fn stamp(unix: i64) -> String {
    let t = local(unix);
    format!(
        "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// The weekday within the last week, otherwise the date.
pub fn date(used: i64, now: i64, norwegian: bool) -> String {
    let (time, today) = (local(used), local(now));
    let dot = if norwegian { "." } else { "" };
    let format = if days_ago(used, now) < 7 {
        "dddd".to_owned()
    } else if time.wYear == today.wYear {
        format!("d{dot} MMM")
    } else {
        format!("d{dot} MMM yyyy")
    };
    let locale = HSTRING::from(if norwegian { "nb-NO" } else { "en-GB" });
    let mut text = [0u16; 64];
    // SAFETY: the strings and the date outlive the call, and Windows gets the buffer's real size.
    let length = unsafe {
        GetDateFormatEx(
            &locale,
            ENUM_DATE_FORMATS_FLAGS(0),
            Some(&time),
            &HSTRING::from(format),
            Some(&mut text),
            PCWSTR::null(),
        )
    };
    String::from_utf16_lossy(&text[..(length as usize).saturating_sub(1)])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-28 12:00 UTC, a Monday.
    const NOW: i64 = 1_798_459_200;
    const DAY: i64 = 86_400;

    #[test]
    fn counts_calendar_days_and_words_dates() {
        assert!(stamp(NOW).starts_with("2026-12-28 1"));
        assert_eq!(days_ago(NOW, NOW), 0);
        assert_eq!(days_ago(NOW - DAY, NOW), 1);
        assert_eq!(date(NOW - 3 * DAY, NOW, false), "Friday");
        assert_eq!(date(NOW - 10 * DAY, NOW, false), "18 Dec");
        assert_eq!(date(NOW - 10 * DAY, NOW, true), "18. des.");
        assert_eq!(date(NOW - 400 * DAY, NOW, false), "23 Nov 2025");
    }
}
