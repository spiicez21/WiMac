//! "Today" panel data: a month calendar and a few system figures (M6
//! widgets, see `docs/M6_PLAN.md` §5). Opt-in: the clock opens it only when
//! Settings > Bar > "Clicking the clock opens" is "Today"; Win+Alt+T always opens it.
//!
//! All local: no network, nothing stored. CPU use is sampled only while the
//! panel is open.

use std::cell::Cell;

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::GetSystemTimes;

/// Hotkey id for Win+Alt+T; also posted as a thread `WM_HOTKEY` by Settings
/// and by `wimac.exe --today` (via the bar's "today" event).
pub const HOTKEY_ID: i32 = 36;

/// Month names for the calendar header.
pub const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Weekday headers, Monday first (ISO 8601).
pub const WEEKDAYS: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];

/// Pure: leap year in the Gregorian calendar?
pub fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// Pure: days in month `m` (1..=12) of year `y`.
pub fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(y) => 29,
        _ => 28,
    }
}

/// Pure: day of the week, 0 = Monday … 6 = Sunday (Sakamoto's method).
pub fn weekday(y: i32, m: u32, d: u32) -> u32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let sunday_first =
        (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d as i32).rem_euclid(7);
    ((sunday_first + 6) % 7) as u32
}

/// Pure: the month `delta` months away from (`y`, `m`).
pub fn add_months(y: i32, m: u32, delta: i32) -> (i32, u32) {
    let idx = y * 12 + (m as i32 - 1) + delta;
    (idx.div_euclid(12), (idx.rem_euclid(12) + 1) as u32)
}

/// Pure: 6 weeks × 7 days of day numbers, `None` outside the month.
pub fn month_grid(y: i32, m: u32) -> [Option<u32>; 42] {
    let mut grid = [None; 42];
    let first = weekday(y, m, 1) as usize;
    for d in 1..=days_in_month(y, m) {
        grid[first + d as usize - 1] = Some(d);
    }
    grid
}

/// Pure: busy fraction from two (idle, total) CPU-time samples.
pub fn cpu_fraction(prev: (u64, u64), now: (u64, u64)) -> Option<f32> {
    let idle = now.0.checked_sub(prev.0)?;
    let total = now.1.checked_sub(prev.1)?;
    (total > 0).then(|| (1.0 - idle as f32 / total as f32).clamp(0.0, 1.0))
}

/// How a meter should read: fine, busy or high.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Green.
    Ok,
    /// Amber.
    Busy,
    /// Red.
    High,
}

/// Pure: level for a usage fraction (CPU, memory); for battery pass
/// `1.0 - charge`, so a low battery reads as high.
pub fn level(frac: f32) -> Level {
    if frac >= 0.85 {
        Level::High
    } else if frac >= 0.6 {
        Level::Busy
    } else {
        Level::Ok
    }
}

/// Pure: "3 d 4 h", "5 h 12 min", "7 min".
pub fn format_uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3_600 % 24, secs / 60 % 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m} min")
    } else {
        format!("{m} min")
    }
}

/// Today's date: (year, month 1..=12, day).
pub fn today() -> (i32, u32, u32) {
    // SAFETY: no preconditions.
    let t = unsafe { GetLocalTime() };
    (i32::from(t.wYear), u32::from(t.wMonth), u32::from(t.wDay))
}

/// System figures shown in the panel.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    /// CPU busy fraction since the previous sample (`None` on the first).
    pub cpu: Option<f32>,
    /// Physical memory in use, 0..=100.
    pub memory: u32,
    /// Battery percent and whether it's charging (`None` on desktops).
    pub battery: Option<(u8, bool)>,
    /// Time since Windows started, in seconds.
    pub uptime: u64,
}

thread_local! {
    static LAST_CPU: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
}

fn ft(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

/// Take a sample. Call once on open, then on the panel's refresh timer.
pub fn sample() -> Stats {
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: valid out-pointers.
    let cpu_now = unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }
        .ok()
        // Kernel time includes idle time.
        .map(|_| (ft(idle), ft(kernel) + ft(user)));
    let cpu = cpu_now.and_then(|now| {
        let prev = LAST_CPU.with(|c| c.replace(Some(now)));
        prev.and_then(|p| cpu_fraction(p, now))
    });
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: sized out-struct.
    let memory = unsafe { GlobalMemoryStatusEx(&mut mem) }
        .map(|_| mem.dwMemoryLoad)
        .unwrap_or(0);
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: valid out-struct.
    let battery = unsafe { GetSystemPowerStatus(&mut power) }
        .ok()
        .and_then(|_| {
            // 128 = no system battery, 255 = unknown.
            (power.BatteryFlag & 128 == 0 && power.BatteryLifePercent <= 100)
                .then_some((power.BatteryLifePercent, power.ACLineStatus == 1))
        });
    // SAFETY: no preconditions.
    let uptime = unsafe { GetTickCount64() } / 1000;
    Stats {
        cpu,
        memory,
        battery,
        uptime,
    }
}

/// Forget the previous CPU sample (the next panel starts fresh).
pub fn reset() {
    LAST_CPU.with(|c| c.set(None));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekdays_match_known_dates() {
        assert_eq!(weekday(2026, 12, 7), 0, "Mon 7 Dec 2026");
        assert_eq!(weekday(2000, 1, 1), 5, "Sat 1 Jan 2000");
        assert_eq!(weekday(2024, 2, 29), 3, "Thu 29 Feb 2024");
    }

    #[test]
    fn month_lengths_and_leap_years() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(1900, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
        assert_eq!(days_in_month(2026, 4), 30);
    }

    #[test]
    fn month_navigation_wraps_years() {
        assert_eq!(add_months(2026, 12, 1), (2027, 1));
        assert_eq!(add_months(2026, 1, -1), (2025, 12));
        assert_eq!(add_months(2026, 6, -18), (2024, 12));
    }

    #[test]
    fn grid_places_the_first_on_its_weekday() {
        // December 2026 starts on a Tuesday.
        let g = month_grid(2026, 12);
        assert_eq!(g[0], None);
        assert_eq!(g[1], Some(1));
        assert_eq!(g.iter().flatten().count(), 31);
        assert_eq!(g[1 + 30], Some(31));
    }

    #[test]
    fn cpu_fraction_from_samples() {
        assert_eq!(cpu_fraction((0, 0), (75, 100)), Some(0.25));
        assert_eq!(cpu_fraction((10, 10), (10, 10)), None);
        assert_eq!(
            cpu_fraction((50, 100), (10, 10)),
            None,
            "counter went backwards"
        );
    }

    #[test]
    fn meter_levels() {
        assert_eq!(level(0.2), Level::Ok);
        assert_eq!(level(0.6), Level::Busy);
        assert_eq!(level(0.89), Level::High);
        // Battery at 10% charge reads as high (bad).
        assert_eq!(level(1.0 - 0.10), Level::High);
    }

    #[test]
    fn uptime_reads_naturally() {
        assert_eq!(format_uptime(420), "7 min");
        assert_eq!(format_uptime(5 * 3600 + 12 * 60), "5 h 12 min");
        assert_eq!(format_uptime(3 * 86_400 + 4 * 3600), "3 d 4 h");
    }
}
