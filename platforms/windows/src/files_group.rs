//! A folder sorted by date, split under headings: by how long ago, as File Explorer does
//! (Today, Yesterday, Last week and so on), or with a heading for every day.
//!
//! Everything here goes by days in local time, so a file sits under the day its own date
//! column shows.

use view_core::settings::DateGroups;

/// A day in local time, counted from 1 January 1970.
pub type Day = i32;

/// The key of a file with no date: under every other, as it sorts.
const UNDATED: i64 = i64::MIN;

/// The periods, from the newest: a file's key is how far down this list it is, taken from nought.
const PERIODS: [&str; 9] = ["In the future", "Today", "Yesterday", "Earlier this week", "Last week", "Earlier this month", "Last month", "Earlier this year", "A long time ago"];

pub fn day_of(year: i32, month: u32, day: u32) -> Day {
    let y = (if month <= 2 { year - 1 } else { year }) as i64;
    let era = y.div_euclid(400);
    let of_era = y - era * 400;
    let of_year = (153 * ((month as i64 + 9) % 12) + 2) / 5 + day as i64 - 1;
    (era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468) as Day
}

/// The year, month and day of the month.
pub fn date_of(day: Day) -> (i32, u32, u32) {
    let z = day as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let of_era = z - era * 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let m = (5 * of_year + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    ((year + era * 400 + (month <= 2) as i64) as i32, month as u32, (of_year - (153 * m + 2) / 5 + 1) as u32)
}

/// Today, and the days the periods are counted from.
#[derive(Clone, Copy, Debug)]
pub struct Today {
    day: Day,
    week: Day,
    month: Day,
    last_month: Day,
    year: Day,
}

impl Today {
    /// `first` is the day weeks start on, as Windows counts them: 0 for Monday to 6 for Sunday.
    pub fn new(day: Day, first: u32) -> Today {
        let (y, m, _) = date_of(day);
        // 1 January 1970 was a Thursday.
        let weekday = (day + 3).rem_euclid(7);
        let last_month = if m == 1 { day_of(y - 1, 12, 1) } else { day_of(y, m - 1, 1) };
        Today { day, week: day - (weekday - first as i32).rem_euclid(7), month: day_of(y, m, 1), last_month, year: day_of(y, 1, 1) }
    }

    fn period(&self, day: Day) -> usize {
        // Each is what's left of its stretch once the ones above have had theirs, so a day last
        // week that was also last month is last week's.
        let from = [self.day + 1, self.day, self.day - 1, self.week, self.week - 7, self.month, self.last_month, self.year];
        from.iter().position(|&start| day >= start).unwrap_or(from.len())
    }
}

/// What a file is filed under. Files with the same key share a heading, and a later day never
/// has a smaller key than an earlier one, so a list in date order is in key order too.
pub fn key(groups: DateGroups, day: Option<Day>, today: &Today) -> i64 {
    match (day, groups) {
        (None, _) => UNDATED,
        (Some(day), DateGroups::Days) => day as i64,
        (Some(day), _) => -(today.period(day) as i64),
    }
}

/// The heading over the files with this key. `long` writes a day out in full.
pub fn label(groups: DateGroups, key: i64, today: &Today, long: impl Fn(Day) -> String) -> String {
    if key == UNDATED {
        return "No date".into();
    }
    match groups {
        DateGroups::Days if key == today.day as i64 => "Today".into(),
        DateGroups::Days if key == today.day as i64 - 1 => "Yesterday".into(),
        DateGroups::Days => long(key as Day),
        _ => PERIODS[(-key).clamp(0, PERIODS.len() as i64 - 1) as usize].into(),
    }
}

/// Today as this PC has it, with weeks starting on the day the user's region starts them.
pub fn today() -> Today {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_IFIRSTDAYOFWEEK};
    use windows::Win32::System::SystemInformation::GetLocalTime;
    use windows::core::PCWSTR;
    let now = unsafe { GetLocalTime() };
    let mut first = [0u16; 4];
    let got = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IFIRSTDAYOFWEEK, Some(&mut first)) };
    let first = if got > 0 { (first[0] as u32).wrapping_sub('0' as u32) } else { 0 };
    Today::new(day_of(now.wYear as i32, now.wMonth as u32, now.wDay as u32), if first < 7 { first } else { 0 })
}

/// The local day a file time falls on.
pub fn local_day(t: std::time::SystemTime) -> Option<Day> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(day_of(local.wYear as i32, local.wMonth as u32, local.wDay as u32))
}

/// A day written out in full, in the user's own long date format: "12 December 2026".
pub fn long_date(day: Day) -> String {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::Globalization::{DATE_LONGDATE, GetDateFormatEx};
    use windows::core::PCWSTR;
    let (y, m, d) = date_of(day);
    let when = SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, ..Default::default() };
    let mut text = [0u16; 96];
    unsafe { GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, Some(&when), PCWSTR::null(), Some(&mut text), PCWSTR::null()) };
    let written = crate::util::from_wide(&text);
    if written.is_empty() { format!("{y}-{m:02}-{d:02}") } else { written }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_and_dates_agree() {
        assert_eq!(day_of(1970, 1, 1), 0);
        assert_eq!(day_of(2000, 3, 1), 11_017);
        assert_eq!(date_of(11_017), (2000, 3, 1));
        assert_eq!(date_of(day_of(2024, 2, 29)), (2024, 2, 29));
        assert_eq!(day_of(2024, 3, 1) - day_of(2024, 2, 28), 2);
        assert_eq!(day_of(2026, 3, 1) - day_of(2026, 2, 28), 1);
        for day in (-1000..30_000).step_by(37) {
            let (y, m, d) = date_of(day);
            assert_eq!(day_of(y, m, d), day);
        }
    }

    #[test]
    fn periods_are_file_explorers() {
        // Saturday 12 December 2026, in a week that starts on Monday the 7th.
        let today = Today::new(day_of(2026, 12, 12), 0);
        let named = |m: u32, d: u32, y: i32| label(DateGroups::Periods, key(DateGroups::Periods, Some(day_of(y, m, d)), &today), &today, |_| String::new());
        assert_eq!(named(12, 13, 2026), "In the future");
        assert_eq!(named(12, 12, 2026), "Today");
        assert_eq!(named(12, 11, 2026), "Yesterday");
        assert_eq!(named(12, 10, 2026), "Earlier this week");
        assert_eq!(named(12, 7, 2026), "Earlier this week");
        assert_eq!(named(12, 6, 2026), "Last week");
        assert_eq!(named(11, 30, 2026), "Last week");
        assert_eq!(named(11, 29, 2026), "Last month");
        assert_eq!(named(11, 1, 2026), "Last month");
        assert_eq!(named(10, 31, 2026), "Earlier this year");
        assert_eq!(named(1, 1, 2026), "Earlier this year");
        assert_eq!(named(12, 31, 2025), "A long time ago");
        // Late in a month there are days of it before last week.
        let late = Today::new(day_of(2026, 12, 30), 0);
        assert_eq!(label(DateGroups::Periods, key(DateGroups::Periods, Some(day_of(2026, 12, 3)), &late), &late, |_| String::new()), "Earlier this month");
        // Where weeks start on Sunday, Sunday the 6th is this week's.
        let sunday = Today::new(day_of(2026, 12, 12), 6);
        assert_eq!(label(DateGroups::Periods, key(DateGroups::Periods, Some(day_of(2026, 12, 6)), &sunday), &sunday, |_| String::new()), "Earlier this week");
        // In January last month is last year's.
        let january = Today::new(day_of(2027, 1, 20), 0);
        assert_eq!(label(DateGroups::Periods, key(DateGroups::Periods, Some(day_of(2026, 12, 25)), &january), &january, |_| String::new()), "Last month");
        assert_eq!(label(DateGroups::Periods, key(DateGroups::Periods, Some(day_of(2026, 11, 25)), &january), &january, |_| String::new()), "A long time ago");
    }

    #[test]
    fn a_later_day_never_sorts_under_an_earlier_one() {
        for first in 0..7 {
            for start in (day_of(2026, 1, 1)..day_of(2027, 3, 1)).step_by(3) {
                let today = Today::new(start, first);
                for groups in [DateGroups::Periods, DateGroups::Days] {
                    let mut last = key(groups, None, &today);
                    for day in start - 800..start + 3 {
                        let now = key(groups, Some(day), &today);
                        assert!(now >= last, "{groups:?} {day} from {start}");
                        last = now;
                    }
                }
            }
        }
    }

    #[test]
    fn days_are_named_or_written_out() {
        let today = Today::new(day_of(2026, 12, 12), 0);
        let named = |day: Option<Day>| label(DateGroups::Days, key(DateGroups::Days, day, &today), &today, |d| format!("{:?}", date_of(d)));
        assert_eq!(named(Some(day_of(2026, 12, 12))), "Today");
        assert_eq!(named(Some(day_of(2026, 12, 11))), "Yesterday");
        assert_eq!(named(Some(day_of(2026, 12, 10))), "(2026, 12, 10)");
        assert_eq!(named(None), "No date");
    }
}
