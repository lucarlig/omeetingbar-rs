//! `omeetingbar agenda FIRST-DATE`: six weeks of Google Calendar as JSON, for a
//! month view such as a clock's. Prints
//! `{"status": ..., "days": {"2026-01-31": [{"title", "time", "allDay"}]}}`,
//! where the status is `ok`, `partial`, `unavailable` or `disconnected`.

use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;

use chrono::{Days, Local, NaiveDate, TimeZone};
use serde_json::{Value, json};

use crate::cache;
use crate::event::{Event, local_time, midnight};
use crate::google::{self, Fetched};
use crate::login::LoginError;

pub const COPY_FILE: &str = "agenda.json";

const DAYS: u64 = 42;
/// How long an answer is given again without asking Google.
const FRESH_SECONDS: i64 = 300;
const MAX_COPIES: usize = 6;

pub fn run(args: &[String], now: i64) -> ExitCode {
    let first = args.first().and_then(|date| date.parse::<NaiveDate>().ok());
    let force = args.get(1).is_some_and(|flag| flag == "--refresh");
    let (Some(first), true) = (first, args.len() == 1 + usize::from(force)) else {
        eprintln!("Usage: omeetingbar agenda YYYY-MM-DD [--refresh]");
        return ExitCode::from(2);
    };
    let path = cache::runtime_dir().join(COPY_FILE);
    let mut copies = cache::load(&path);
    let copy = copies[first.to_string()].take();
    let is_fresh =
        copy["read_at"].as_i64().is_some_and(|read_at| (0..FRESH_SECONDS).contains(&(now - read_at)));
    let answer = if is_fresh && !force {
        copy["answer"].clone()
    } else {
        let window = (midnight(first), midnight(first + Days::new(DAYS)));
        let answer = to_answer(google::fetch(&BTreeSet::new(), window), first);
        if answer["status"] != "unavailable" {
            keep(&mut copies, first, now, &answer);
            // Without the copy, the next look asks Google again.
            let _ = cache::write(&path, &copies);
            answer
        } else if copy.is_object() {
            // The last answer is better than none.
            json!({"status": "partial", "days": copy["answer"]["days"]})
        } else {
            answer
        }
    };
    println!("{answer}");
    ExitCode::SUCCESS
}

/// Puts an answer into the copies, which hold the months asked for last.
fn keep(copies: &mut Value, first: NaiveDate, now: i64, answer: &Value) {
    copies[first.to_string()] = json!({"read_at": now, "answer": answer});
    let Some(copies) = copies.as_object_mut() else { return };
    while copies.len() > MAX_COPIES {
        let read_at = |copy: &Value| copy["read_at"].as_i64().unwrap_or(0);
        let oldest = copies.iter().min_by_key(|(_, copy)| read_at(copy)).map(|(first, _)| first.clone());
        copies.remove(&oldest.unwrap_or_default());
    }
}

fn to_answer(fetched: Result<Fetched, LoginError>, first: NaiveDate) -> Value {
    let fetched = match fetched {
        Ok(fetched) => fetched,
        Err(LoginError::NoAccount) => return json!({"status": "disconnected", "days": {}}),
        Err(_) => return json!({"status": "unavailable", "days": {}}),
    };
    let is_whole = fetched.failed.is_empty() && fetched.lost_accounts.is_empty() && fetched.capped.is_empty();
    let status = match (is_whole, fetched.calendars.is_empty()) {
        (true, _) => "ok",
        (false, false) => "partial",
        (false, true) => "unavailable",
    };
    let events = fetched.calendars.into_iter().flat_map(|calendar| calendar.events);
    json!({"status": status, "days": by_day(events, first)})
}

/// Every day a meeting touches; its time stands on the first one only.
fn by_day(events: impl Iterator<Item = Event>, first: NaiveDate) -> BTreeMap<String, Vec<Value>> {
    let mut entries = BTreeSet::new();
    for event in events {
        let (begins, ends, time) = match (event.date, event.end_date) {
            (Some(begins), Some(ends)) => (begins, ends.max(begins + Days::new(1)), String::new()),
            _ => {
                let begins = local_time(event.start).date();
                // One that ends at midnight does not touch the next day.
                let last = local_time((event.end - 1).max(event.start)).date();
                let time = Local.timestamp_opt(event.start, 0).single().map(|time| time.to_rfc3339());
                (begins, last + Days::new(1), time.unwrap_or_default())
            }
        };
        // The id makes one of a meeting that is in two calendars.
        entries.insert((begins, time, event.title, ends, event.id));
    }
    let mut days: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (begins, time, title, ends, _) in entries {
        let shown = first.max(begins)..ends.min(first + Days::new(DAYS));
        for day in shown.start.iter_days().take_while(|day| *day < shown.end) {
            days.entry(day.to_string()).or_default().push(json!({
                "title": title,
                "time": if day == begins { time.as_str() } else { "" },
                "allDay": time.is_empty(),
            }));
        }
    }
    days
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Details;

    fn event(title: &str, start: (&str, i64), end: (&str, i64), all_day: bool) -> Event {
        let epoch = |(date, hour): (&str, i64)| midnight(date.parse().unwrap()) + hour * 3600;
        let details = Details {
            uid: title,
            title,
            location: "",
            description: "",
            conference: "",
            google_conference: "",
            calendar: "Team",
            calendar_uid: "team",
            all_day,
            declined: false,
        };
        Event::new(&details, epoch(start), epoch(end))
    }

    #[test]
    fn meetings_stand_on_every_day_they_touch() {
        let events = vec![
            event("late", ("2026-01-05", 22), ("2026-01-06", 0), false),
            event("night", ("2026-01-05", 23), ("2026-01-06", 2), false),
            event("early", ("2026-01-05", 8), ("2026-01-05", 9), false),
            event("early", ("2026-01-05", 8), ("2026-01-05", 9), false),
            event("trip", ("2025-12-30", 0), ("2026-01-02", 0), true),
            event("after", ("2026-02-12", 0), ("2026-02-13", 0), true),
        ];
        let days = by_day(events.into_iter(), "2026-01-01".parse().unwrap());
        let titles = |day: &str| -> Vec<&str> {
            days.get(day).into_iter().flatten().map(|entry| entry["title"].as_str().unwrap()).collect()
        };
        assert_eq!(days.keys().collect::<Vec<_>>(), ["2026-01-01", "2026-01-05", "2026-01-06"]);
        assert_eq!(titles("2026-01-01"), ["trip"]);
        assert_eq!(titles("2026-01-05"), ["early", "late", "night"]);
        assert_eq!(titles("2026-01-06"), ["night"]);
        assert_eq!(days["2026-01-01"][0]["allDay"], true);
        assert_eq!(days["2026-01-06"][0], json!({"title": "night", "time": "", "allDay": false}));
        assert!(days["2026-01-05"][0]["time"].as_str().unwrap().starts_with("2026-01-05T08:00:00"));
    }

    #[test]
    fn the_status_says_what_is_missing() {
        let first = "2026-01-01".parse().unwrap();
        let status = |fetched| to_answer(fetched, first)["status"].as_str().unwrap().to_string();
        assert_eq!(status(Err(LoginError::NoAccount)), "disconnected");
        assert_eq!(status(Err(LoginError::SignIn)), "unavailable");
        assert_eq!(status(Ok(Fetched::default())), "ok");
        let lost = || Fetched { lost_accounts: vec!["HTTP 500".into()], ..Fetched::default() };
        assert_eq!(status(Ok(lost())), "unavailable");
        let calendar = google::Calendar { uid: "a".into(), name: "A".into(), events: Vec::new() };
        assert_eq!(status(Ok(Fetched { calendars: vec![calendar], ..lost() })), "partial");
    }

    #[test]
    fn the_months_seen_last_are_kept() {
        let mut copies = json!({});
        for (now, month) in [(10, 1), (20, 2), (30, 3), (40, 4), (50, 5), (60, 6), (70, 1), (80, 7)] {
            keep(
                &mut copies,
                NaiveDate::from_ymd_opt(2026, month, 1).unwrap(),
                now,
                &json!({"month": month}),
            );
        }
        let kept: Vec<&String> = copies.as_object().unwrap().keys().collect();
        assert_eq!(kept.len(), MAX_COPIES);
        assert!(!kept.contains(&&"2026-02-01".to_string()), "the oldest goes first");
        assert_eq!(copies["2026-01-01"], json!({"read_at": 70, "answer": {"month": 1}}));
    }
}
