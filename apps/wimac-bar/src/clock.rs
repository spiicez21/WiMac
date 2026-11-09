//! Locale-aware date and time text, and minute-aligned wakeup timing.

use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows_core::{PCWSTR, w};

/// `(date, time)` for now, e.g. `("Mon 9 Nov", "15:42")`, using the user's
/// locale for names and the 12/24-hour setting.
pub fn now_text() -> (String, String) {
    let mut date = [0u16; 64];
    let mut time = [0u16; 64];
    // SAFETY: null locale = user default; null date/time = now; buffers are
    // valid writable slices whose lengths the API receives.
    let (dn, tn) = unsafe {
        (
            GetDateFormatEx(
                PCWSTR::null(),
                Default::default(),
                None,
                w!("ddd d MMM"),
                Some(&mut date),
                PCWSTR::null(),
            ),
            GetTimeFormatEx(
                PCWSTR::null(),
                TIME_NOSECONDS,
                None,
                PCWSTR::null(),
                Some(&mut time),
            ),
        )
    };
    let to_string = |buf: &[u16], n: i32| {
        // n includes the terminating NUL; 0 means failure.
        let len = usize::try_from(n).unwrap_or(0).saturating_sub(1);
        String::from_utf16_lossy(&buf[..len.min(buf.len())])
    };
    (to_string(&date, dn), to_string(&time, tn))
}

/// Milliseconds until the next wall-clock minute, plus a small margin.
pub fn ms_to_next_minute() -> u32 {
    // SAFETY: no preconditions.
    let t = unsafe { GetLocalTime() };
    next_minute_delay(t.wSecond, t.wMilliseconds)
}

/// Pure helper for [`ms_to_next_minute`].
pub fn next_minute_delay(second: u16, millis: u16) -> u32 {
    let elapsed = u32::from(second.min(59)) * 1000 + u32::from(millis.min(999));
    60_000 - elapsed + 20
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_lands_just_after_the_minute() {
        assert_eq!(next_minute_delay(0, 0), 60_020);
        assert_eq!(next_minute_delay(59, 999), 21);
        assert_eq!(
            next_minute_delay(61, 5000),
            21,
            "leap second / bad input clamps"
        );
    }

    #[test]
    fn formats_non_empty_text() {
        let (d, t) = now_text();
        assert!(!d.is_empty() && !t.is_empty(), "{d:?} {t:?}");
        assert!(t.chars().any(|c| c.is_ascii_digit()));
    }
}
