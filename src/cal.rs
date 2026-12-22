//! Calendar overlay: day, week and month views of Home Assistant calendars
//! (calendar.get_events).

use crate::clock;
use serde_json::Value;

pub const DAY: i32 = 0;
pub const WEEK: i32 = 1;
#[allow(dead_code)]
pub const MONTH: i32 = 2;

pub struct Event {
    /// local days, end exclusive
    pub first: i64,
    pub last: i64,
    /// minutes after midnight on the first and last day (None: all day)
    pub start: Option<(u32, u32)>,
    pub end: Option<(u32, u32)>,
    pub title: String,
    pub cal: usize,
}

pub struct Cal {
    pub mode: i32,
    /// the day the view is built around (local days)
    pub anchor: i64,
    pub events: Vec<Event>,
    /// the range the events were fetched for
    pub fetched: Option<(i64, i64)>,
}

impl Cal {
    pub fn new() -> Cal {
        Cal { mode: DAY, anchor: clock::local_days(clock::unix_now()), events: Vec::new(), fetched: None }
    }

    /// days shown by the current view: [from, to)
    pub fn range(&self) -> (i64, i64) {
        match self.mode {
            DAY => (self.anchor, self.anchor + 1),
            WEEK => {
                let monday = self.anchor - clock::weekday_of(self.anchor) as i64;
                (monday, monday + 7)
            }
            _ => {
                let (y, m, _) = clock::civil_from_days(self.anchor);
                let first = clock::days_from_civil(y, m, 1);
                let start = first - clock::weekday_of(first) as i64;
                (start, start + 42)
            }
        }
    }

    /// move by one view (day, week or month)
    pub fn nav(&mut self, delta: i32) {
        match self.mode {
            DAY => self.anchor += delta as i64,
            WEEK => self.anchor += 7 * delta as i64,
            _ => {
                let (y, m, _) = clock::civil_from_days(self.anchor);
                let idx = y * 12 + (m as i64 - 1) + delta as i64;
                self.anchor = clock::days_from_civil(idx.div_euclid(12), (idx.rem_euclid(12) + 1) as u32, 1);
            }
        }
    }

    pub fn title(&self) -> String {
        let (y, m, d) = clock::civil_from_days(self.anchor);
        match self.mode {
            DAY => {
                let today = clock::local_days(clock::unix_now());
                let prefix = match self.anchor - today {
                    0 => "Heute · ",
                    1 => "Morgen · ",
                    -1 => "Gestern · ",
                    _ => "",
                };
                format!("{prefix}{}, {}. {} {}", clock::weekday_name(clock::weekday_of(self.anchor)), d, clock::month_name(m), y)
            }
            WEEK => {
                let (a, b) = self.range();
                let (_, ma, da) = clock::civil_from_days(a);
                let (yb, mb, db) = clock::civil_from_days(b - 1);
                if ma == mb {
                    format!("KW {} · {}. – {}. {} {}", clock::iso_week(a), da, db, clock::month_name(mb), yb)
                } else {
                    format!("KW {} · {}. {} – {}. {} {}", clock::iso_week(a), da, clock::month_name(ma), db, clock::month_name(mb), yb)
                }
            }
            _ => format!("{} {}", clock::month_name(m), y),
        }
    }

    /// calendar.get_events response: {"calendar.x": {"events": [...]}, ...}
    pub fn set_events(&mut self, resp: &Value, calendars: &[String]) {
        self.events.clear();
        for (i, id) in calendars.iter().enumerate() {
            for e in resp[id]["events"].as_array().into_iter().flatten() {
                let (s, en) = (e["start"].as_str().unwrap_or(""), e["end"].as_str().unwrap_or(""));
                let title = e["summary"].as_str().unwrap_or("").to_string();
                let ev = if s.len() == 10 {
                    let day = |v: &str| -> Option<i64> {
                        Some(clock::days_from_civil(v.get(0..4)?.parse().ok()?, v.get(5..7)?.parse().ok()?, v.get(8..10)?.parse().ok()?))
                    };
                    let (Some(a), Some(b)) = (day(s), day(en)) else { continue };
                    Event { first: a, last: b.max(a + 1), start: None, end: None, title, cal: i }
                } else {
                    let (Some(a), Some(b)) = (clock::iso_unix(s), clock::iso_unix(en)) else { continue };
                    let (la, lb) = (clock::local(a), clock::local(b));
                    Event {
                        first: clock::local_days(a),
                        last: clock::local_days((b - 1).max(a)) + 1,
                        start: Some((la.hour, la.minute)),
                        end: Some((lb.hour, lb.minute)),
                        title,
                        cal: i,
                    }
                };
                self.events.push(ev);
            }
        }
        // all-day first, then by start
        self.events.sort_by_key(|e| (e.first, e.start.is_some(), e.start));
    }

    /// events touching one day, all-day ones first
    pub fn on_day(&self, day: i64) -> Vec<&Event> {
        let mut v: Vec<&Event> = self.events.iter().filter(|e| e.first <= day && day < e.last).collect();
        v.sort_by_key(|e| (e.start.is_some() && e.first == day, e.start));
        v
    }
}

pub fn time_label(e: &Event, day: i64) -> String {
    match (e.start, e.end) {
        (Some((h1, m1)), Some((h2, m2))) => {
            let from = if e.first == day { format!("{h1:02}:{m1:02}") } else { "…".into() };
            let to = if e.last - 1 == day { format!("{h2:02}:{m2:02}") } else { "…".into() };
            format!("{from} – {to}")
        }
        _ => "ganztägig".into(),
    }
}
