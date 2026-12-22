//! Local time for Vienna (CET/CEST) without a zoneinfo database, and German
//! date strings. EU rule: summer time from the last Sunday of March 01:00 UTC
//! to the last Sunday of October 01:00 UTC.

use std::time::{SystemTime, UNIX_EPOCH};

pub struct Local {
    pub year: i64,
    pub month: u32, // 1..12
    pub day: u32,
    pub weekday: u32, // 0 = Monday
    pub hour: u32,
    pub minute: u32,
}

/// days since 1970-01-01 -> (year, month, day)
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// unix seconds of the last Sunday of `month` at 01:00 UTC
fn last_sunday_0100(year: i64, month: u32) -> i64 {
    let last = days_from_civil(year, month, 31);
    let weekday = (last + 3).rem_euclid(7); // 0 = Monday (1970-01-01 was a Thursday)
    (last - (weekday + 1) % 7) * 86_400 + 3_600
}

pub fn utc_offset(unix: i64) -> i64 {
    let (y, _, _) = civil_from_days(unix.div_euclid(86_400));
    if unix >= last_sunday_0100(y, 3) && unix < last_sunday_0100(y, 10) {
        7_200
    } else {
        3_600
    }
}

pub fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn local(unix: i64) -> Local {
    let t = unix + utc_offset(unix);
    let days = t.div_euclid(86_400);
    let secs = t.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Local {
        year,
        month,
        day,
        weekday: (days + 3).rem_euclid(7) as u32,
        hour: (secs / 3600) as u32,
        minute: (secs % 3600 / 60) as u32,
    }
}

/// a clock before 2020 means NTP has not set it yet
pub fn is_set(unix: i64) -> bool {
    unix > 1_577_836_800
}

const WEEKDAYS: [&str; 7] = ["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"];
const MONTHS: [&str; 12] = [
    "Jänner", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober",
    "November", "Dezember",
];

/// local calendar day (days since 1970-01-01) of a unix time
pub fn local_days(unix: i64) -> i64 {
    (unix + utc_offset(unix)).div_euclid(86_400)
}

/// 0 = Monday
pub fn weekday_of(days: i64) -> u32 {
    (days + 3).rem_euclid(7) as u32
}

pub fn weekday_name(wd: u32) -> &'static str {
    WEEKDAYS[wd as usize % 7]
}

pub fn month_name(m: u32) -> &'static str {
    MONTHS[(m as usize + 11) % 12]
}

/// ISO 8601 week number of a day
pub fn iso_week(days: i64) -> u32 {
    let thursday = days - weekday_of(days) as i64 + 3;
    let (y, _, _) = civil_from_days(thursday);
    ((thursday - days_from_civil(y, 1, 1)) / 7 + 1) as u32
}

pub fn time_string(l: &Local) -> String {
    format!("{:02}:{:02}", l.hour, l.minute)
}

pub fn date_string(l: &Local) -> String {
    format!("{}, {}. {}", WEEKDAYS[l.weekday as usize], l.day, MONTHS[l.month as usize - 1])
}

pub fn date_short(l: &Local) -> String {
    format!("{}, {}. {}", short_weekday(l.weekday), l.day, MONTHS[l.month as usize - 1])
}

pub fn short_weekday(wd: u32) -> &'static str {
    ["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"][wd as usize % 7]
}

/// "2026-12-08T14:43:00+00:00"
pub fn iso_utc(t: i64) -> String {
    let (y, m, d) = civil_from_days(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+00:00", s / 3600, s % 3600 / 60, s % 60)
}

/// unix seconds of an ISO date-time like "2026-12-09T11:00:00+00:00" (or Z)
pub fn iso_unix(s: &str) -> Option<i64> {
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    let h: i64 = s.get(11..13)?.parse().ok()?;
    let mi: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19).and_then(|v| v.parse().ok()).unwrap_or(0);
    let rest = s.get(19..).unwrap_or("");
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let off = if rest.is_empty() || rest.starts_with('Z') {
        0
    } else {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        let om: i64 = rest.get(4..6).and_then(|v| v.parse().ok()).unwrap_or(0);
        sign * (oh * 3600 + om * 60)
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + sec - off)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dst() {
        // 2026-03-29 00:59:59 UTC is winter, 01:00:00 summer
        assert_eq!(utc_offset(1_774_745_999), 3_600);
        assert_eq!(utc_offset(1_774_746_000), 7_200);
        // 2026-10-25 01:00:00 UTC back to winter
        assert_eq!(utc_offset(1_792_890_000), 3_600);
        assert_eq!(utc_offset(1_792_889_999), 7_200);
        let l = local(1_796_740_980); // 2026-12-08 14:43 UTC
        assert_eq!((l.year, l.month, l.day, l.hour, l.minute, l.weekday), (2026, 12, 8, 15, 43, 1));
        assert_eq!(iso_unix("2026-12-08T14:43:00+00:00"), Some(1_796_740_980));
        assert_eq!(iso_utc(1_796_740_980), "2026-12-08T14:43:00+00:00");
        let d = days_from_civil(2026, 12, 9);
        assert_eq!(weekday_of(d), 2);
        assert_eq!(iso_week(d), 50);
        assert_eq!(iso_week(days_from_civil(2027, 1, 1)), 53);
        assert_eq!(iso_unix("2026-12-08T15:43:00.000+01:00"), Some(1_796_740_980));
    }
}
