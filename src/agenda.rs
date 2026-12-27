//! `omeetingbar agenda FIRST-DATE`: six weeks of Google Calendar as JSON, for a
//! month view such as a clock's. Prints
//! `{"status": ..., "days": {"2026-01-31": [{"title", "time", "allDay"}]}}`,
//! where the status is `ok`, `partial`, `unavailable` or `disconnected`. An
//! answer has a largest size, and one that had to leave entries out is `partial`.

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
/// More than fits on a screen. The rest of a day is left out.
const MAX_PER_DAY: usize = 50;
/// The entries of one answer as JSON, so that neither the runtime directory, which
/// is in memory, nor the reader is filled by a huge calendar.
const MAX_BYTES: usize = 256 * 1024;
/// All copies with room for the rest of the JSON. A larger file is not ours.
const MAX_FILE: u64 = (2 * MAX_COPIES * MAX_BYTES) as u64;

pub fn run(args: &[String], now: i64) -> ExitCode {
    let first = args.first().and_then(|date| date.parse::<NaiveDate>().ok());
    let force = args.get(1).is_some_and(|flag| flag == "--refresh");
    let (Some(first), true) = (first, args.len() == 1 + usize::from(force)) else {
        eprintln!("Usage: omeetingbar agenda YYYY-MM-DD [--refresh]");
        return ExitCode::from(2);
    };
    let path = cache::runtime_dir().join(COPY_FILE);
    let mut copies = cache::load_up_to(&path, MAX_FILE);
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
    let has_none = fetched.calendars.is_empty();
    let events = fetched.calendars.into_iter().flat_map(|calendar| calendar.events);
    let (days, has_all) = by_day(events, first);
    let status = match (is_whole && has_all, has_none) {
        (true, _) => "ok",
        (false, false) => "partial",
        (false, true) => "unavailable",
    };
    json!({"status": status, "days": days})
}

/// Every day a meeting touches; its time stands on the first one only. The second
/// value is false when there were too many and some are left out.
fn by_day(events: impl Iterator<Item = Event>, first: NaiveDate) -> (BTreeMap<String, Vec<Value>>, bool) {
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
    let (mut bytes, mut has_all) = (0, true);
    for (begins, time, title, ends, _) in entries {
        let shown = first.max(begins)..ends.min(first + Days::new(DAYS));
        for day in shown.start.iter_days().take_while(|day| *day < shown.end) {
            let entry = json!({
                "title": title,
                "time": if day == begins { time.as_str() } else { "" },
                "allDay": time.is_empty(),
            });
            let size = entry.to_string().len() + 1;
            let entries = days.entry(day.to_string()).or_default();
            if entries.len() == MAX_PER_DAY || bytes + size > MAX_BYTES {
                has_all = false;
                continue;
            }
            bytes += size;
            entries.push(entry);
        }
    }
    days.retain(|_, entries| !entries.is_empty());
    (days, has_all)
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
        let (days, has_all) = by_day(events.into_iter(), "2026-01-01".parse().unwrap());
        assert!(has_all);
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

    fn answer_of(events: Vec<Event>) -> Value {
        let calendar = google::Calendar { uid: "a".into(), name: "A".into(), events };
        let fetched = Fetched { calendars: vec![calendar], ..Fetched::default() };
        to_answer(Ok(fetched), "2026-01-01".parse().unwrap())
    }

    #[test]
    fn a_full_day_leaves_the_rest_out() {
        let day = |count: usize| {
            let events = (0..count)
                .map(|n| event(&format!("meeting {n:03}"), ("2026-01-05", 8), ("2026-01-05", 9), false));
            let others = [event("other", ("2026-01-06", 8), ("2026-01-06", 9), false)];
            answer_of(events.chain(others).collect())
        };
        let full = day(MAX_PER_DAY);
        assert_eq!(full["status"], "ok");
        assert_eq!(full["days"]["2026-01-05"].as_array().unwrap().len(), MAX_PER_DAY);
        let more = day(MAX_PER_DAY + 1);
        assert_eq!(more["status"], "partial");
        assert_eq!(more["days"]["2026-01-05"], full["days"]["2026-01-05"], "the first ones stay");
        assert_eq!(more["days"]["2026-01-06"].as_array().unwrap().len(), 1, "other days are whole");
    }

    #[test]
    fn a_huge_calendar_stays_small() {
        // Titles that grow in JSON, on every day of the six weeks.
        let events = (0..2000).map(|n| {
            let title = format!("{n:04}{}", "\u{1}\"😀".repeat(60));
            event(&title, ("2025-12-01", 0), ("2026-03-01", 0), true)
        });
        let answer = answer_of(events.collect());
        assert_eq!(answer["status"], "partial");
        assert!(answer.to_string().len() < MAX_BYTES + 4096, "{}", answer.to_string().len());
        // As many of these as can be kept still fit into what is read again.
        let mut copies = json!({});
        for month in 1..=12 {
            keep(&mut copies, NaiveDate::from_ymd_opt(2026, month, 1).unwrap(), i64::from(month), &answer);
        }
        assert!((copies.to_string().len() as u64) < MAX_FILE);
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
