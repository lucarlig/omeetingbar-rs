//! The iCal feeds of `ics_urls`. Their URLs are secrets: a problem names a feed
//! by its place in the list only.
//!
//! Each feed is downloaded every `refresh_seconds`. In between, runs read what it
//! held from `feeds.json` beside the cache.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::ptr;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::event::{
    Details, Event, MAX_EVENTS, Meeting, Reading, SourceError, carried, previous_events, sort,
};
use crate::http::{self, Failure};
use crate::ical::{Component, read_series, unfold};
use crate::inject::TEST_CALENDAR;
use crate::text::short;
use crate::{cache, msg};

pub const COPY_FILE: &str = "feeds.json";

/// For all downloads together: the service ends a run after 45 s, and a run it
/// ends writes no cache.
const BUDGET: Duration = Duration::from_secs(30);
const MAX_PER_FEED: usize = 2000;

/// The `calendar_uid` of a feed's meetings: a key made from the URL, never the
/// URL itself.
pub fn feed_key(url: &str) -> String {
    let hash = Sha256::digest(url.as_bytes());
    "ics-"
        .chars()
        .chain(hash.iter().take(8).flat_map(|byte| format!("{byte:02x}").into_bytes()).map(char::from))
        .collect()
}

/// What one feed's text holds.
pub struct Feed {
    pub name: String,
    pub events: Vec<Event>,
    pub notes: Vec<String>,
    /// Parts that could not be read.
    pub trouble: Vec<String>,
}

pub fn read_text(text: &str, index: usize, key: &str, window: (i64, i64)) -> Option<Feed> {
    let text = unfold(text);
    let calendars = Component::parse(&text);
    let name = calendars.children("VCALENDAR").next()?.text("X-WR-CALNAME");
    let name = if name.is_empty() { format!("ICS {index}") } else { name };

    let mut events = Vec::new();
    let (mut is_capped, mut series_capped) = (false, false);
    let left_out = read_series(&calendars, window, |series| {
        // Cut the series, never the feed.
        series_capped |= series.len() > MAX_EVENTS;
        // Its components: the series itself, and those that change a part of it.
        let mut meetings = HashMap::new();
        for occurrence in series.iter().take(MAX_EVENTS) {
            let (component, all_day) = (occurrence.component, occurrence.start.is_date);
            let meeting = meetings
                .entry((ptr::from_ref(component), all_day))
                .or_insert_with(|| meeting(component, all_day, &name, key));
            if let Some(meeting) = meeting {
                events.push(meeting.at(occurrence.start.epoch(), occurrence.end.epoch()));
            }
        }
        if events.len() > 2 * MAX_PER_FEED {
            keep_first(&mut events);
            is_capped = true;
        }
    });

    let mut notes = Vec::new();
    if events.len() > MAX_PER_FEED {
        keep_first(&mut events);
        is_capped = true;
    }
    if is_capped {
        notes.push(msg!("srcCapped", index, MAX_PER_FEED));
    }
    if left_out.runaway > 0 {
        notes.push(msg!("srcRunaway", index, left_out.runaway));
    }
    if left_out.too_much_work > 0 {
        notes.push(msg!("srcTooMuchWork", index, left_out.too_much_work));
    }
    if series_capped {
        notes.push(msg!("srcSeriesCapped", index, MAX_EVENTS));
    }
    let malformed = left_out.malformed > 0;
    let trouble = if malformed { vec![msg!("srcSeriesSkipped", index)] } else { Vec::new() };
    Some(Feed { name, events, notes, trouble })
}

fn keep_first(events: &mut Vec<Event>) {
    sort(events);
    events.truncate(MAX_PER_FEED);
}

/// None for a meeting that is cancelled.
fn meeting(component: &Component, all_day: bool, calendar: &str, key: &str) -> Option<Meeting> {
    if component.text("STATUS").trim().eq_ignore_ascii_case("CANCELLED") {
        return None;
    }
    Some(Meeting::new(&Details {
        uid: &component.text("UID"),
        title: &component.text("SUMMARY"),
        location: &component.text("LOCATION"),
        description: &component.text("DESCRIPTION"),
        conference: &component.text("CONFERENCE"),
        google_conference: &component.text("X-GOOGLE-CONFERENCE"),
        calendar,
        calendar_uid: key,
        all_day,
        // Only an account knows which attendee the user is.
        declined: false,
    }))
}

fn download(url: &str, index: usize, key: &str, left: Duration, window: (i64, i64)) -> Result<Feed, String> {
    if !url.get(..8).is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://")) {
        return Err(msg!("srcHttpsOnly", index));
    }
    if left < Duration::from_secs(1) {
        return Err(msg!("srcBudget", index));
    }
    let text = http::get(&http::agent(), url, left).map_err(|failure| match failure {
        Failure::Timeout => msg!("srcBudget", index),
        failure => msg!("srcDetail", index, failure.describe()),
    })?;
    read_text(&text, index, key, window).ok_or_else(|| msg!("srcUnparseable", index, "no VCALENDAR"))
}

/// A feed's entry in the local copy.
fn to_copy(feed: &Feed, window: (i64, i64), now: i64) -> Value {
    json!({
        "read_at": now,
        "from": window.0,
        "until": window.1,
        "name": feed.name,
        "notes": feed.notes,
        "events": feed.events,
    })
}

/// The feed of an entry that is new enough and reaches far enough.
fn from_copy(copy: &Value, window: (i64, i64), now: i64, max_age: i64) -> Option<Feed> {
    let number = |key: &str| copy[key].as_i64();
    // An age below zero means the clock went back since.
    let is_fresh = (0..max_age).contains(&(now - number("read_at")?));
    if !is_fresh || number("from")? > window.0 || number("until")? < window.1 {
        return None;
    }
    Some(Feed {
        name: copy["name"].as_str()?.to_string(),
        events: previous_events(copy),
        notes: copy["notes"].as_array()?.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        trouble: Vec::new(),
    })
}

/// `keep` is false for runs that must not write anything.
pub fn read(
    config: &Config,
    window: (i64, i64),
    now: i64,
    cache: &Value,
    copy_path: &Path,
    force: bool,
    keep: bool,
) -> Result<Reading, SourceError> {
    let urls: Vec<&str> =
        config.list("ics_urls").into_iter().map(str::trim).filter(|url| !url.is_empty()).collect();
    if urls.is_empty() {
        return Err(SourceError { message: msg!("icsNoUrls"), keep_stale: false });
    }
    let previous = previous_events(cache);
    let started = Instant::now();
    let max_age = config.int("refresh_seconds");
    // The window moves on until the next download.
    let wide = (window.0, window.1 + max_age.min(86_400) + 900);
    let old_copies = if force { Value::Null } else { cache::load(copy_path) };
    let mut copies = Map::new();
    let mut downloads = 0;
    let mut oldest = now;
    let mut reading = Reading::default();
    let mut failures = Vec::new();
    let (mut read, mut names, mut lost) = (HashSet::new(), HashSet::new(), HashSet::new());
    for (index, url) in urls.into_iter().enumerate() {
        let key = feed_key(url);
        let copy = &old_copies[&key];
        let feed = if let Some(feed) = from_copy(copy, window, now, max_age) {
            oldest = oldest.min(copy["read_at"].as_i64().unwrap_or(now));
            copies.insert(key.clone(), copy.clone());
            Ok(feed)
        } else {
            downloads += 1;
            let left = BUDGET.saturating_sub(started.elapsed());
            download(url, index + 1, &key, left, wide).inspect(|feed| {
                // One with broken parts is read again next time.
                if feed.trouble.is_empty() {
                    copies.insert(key.clone(), to_copy(feed, wide, now));
                }
            })
        };
        match feed {
            Err(failure) => {
                failures.push(failure);
                lost.insert(key);
            }
            Ok(feed) => {
                reading.warnings.extend(feed.notes);
                // Read without an error, a feed is of no use when broken series
                // are all it has left of what it held before.
                let had_events =
                    || previous.iter().any(|event| event.calendar_uid == key && event.end >= window.0);
                if !feed.trouble.is_empty() && feed.events.is_empty() && had_events() {
                    failures.extend(feed.trouble);
                    lost.insert(key);
                } else {
                    reading.warnings.extend(feed.trouble);
                    names.insert(short(&feed.name, 120));
                    read.insert(key);
                }
                let is_current = |event: &Event| event.end > window.0 || event.start >= window.0;
                reading.events.extend(feed.events.into_iter().filter(is_current));
            }
        }
    }
    if keep && downloads > 0 {
        // Without the copy, the next run downloads the feeds again.
        let _ = cache::write(copy_path, &Value::Object(copies));
    }
    (reading.refreshed_at, reading.refresh_ok_at) = (oldest, oldest);

    if read.is_empty() {
        return Err(SourceError { message: msg!("icsNoneReadable", failures.join("; ")), keep_stale: true });
    }
    // A feed that failed keeps its last known meetings: the service withdraws an
    // alert whose meeting is gone from a cache that says "ok".
    let from_feeds = cache["backend"] == "ics";
    let known: HashSet<String> = reading.events.iter().map(|event| event.id.clone()).collect();
    let is_lost = |event: &Event| {
        if event.calendar_uid.is_empty() {
            from_feeds && !names.contains(&event.calendar) && event.calendar != TEST_CALENDAR
        } else {
            lost.contains(&event.calendar_uid) && !read.contains(&event.calendar_uid)
        }
    };
    if lost.difference(&read).next().is_some() {
        let kept: Vec<Event> = previous
            .into_iter()
            .filter(|event| is_lost(event) && !known.contains(&event.id) && event.end >= window.0)
            .collect();
        if !kept.is_empty() {
            failures.push(carried(kept.len()));
        }
        reading.events.extend(kept);
    }
    reading.retry = !failures.is_empty();
    reading.due = Some(oldest + config.refresh_pause());
    if !failures.is_empty() {
        reading.failure = msg!("icsProblems", failures.join("; "));
    }
    Ok(reading)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a feed with this text in it holds from 28 to 30 December 2026.
    fn read(inside: &str) -> Feed {
        let good = "BEGIN:VEVENT\nUID:good\nSUMMARY:Good\nDTSTART:20261228T100000Z\nEND:VEVENT\n";
        let text = format!("BEGIN:VCALENDAR\n{inside}{good}END:VCALENDAR\n");
        let feed = read_text(&text, 1, "ics-a", (1_798_416_000, 1_798_588_800)).unwrap();
        assert_eq!(feed.events.iter().filter(|event| event.title == "Good").count(), 1, "the others stay");
        assert_eq!(feed.trouble, [""; 0]);
        feed
    }

    #[test]
    fn too_much_work_is_left_out_and_reported() {
        let zone = |rule: &str| {
            format!(
                "BEGIN:VTIMEZONE\nTZID:Odd\nBEGIN:STANDARD\nDTSTART:19700101T000000\nTZOFFSETTO:+0100\n\
                 RRULE:{rule}\nEND:STANDARD\nEND:VTIMEZONE\n"
            )
        };
        let event = |start: &str, rule: &str| {
            format!("BEGIN:VEVENT\nUID:a\nSUMMARY:Odd\nDTSTART{start}\nRRULE:{rule}\nEND:VEVENT\n")
        };
        let in_zone = event(";TZID=Odd:20261228T120000", "FREQ=DAILY;COUNT=1");
        assert_eq!(read(&(zone("FREQ=YEARLY") + &in_zone)).events.len(), 2);

        for text in [
            zone("FREQ=SECONDLY") + &in_zone,
            zone("FREQ=HOURLY") + &in_zone,
            event(":00010101T000000Z", "FREQ=HOURLY;COUNT=4294967295"),
        ] {
            let feed = read(&text);
            // Not at a wrong time either.
            assert_eq!(feed.events.len(), 1, "{text}");
            assert_eq!(feed.notes, [msg!("srcTooMuchWork", 1, 1)], "{text}");
        }
        // Series that are fine one by one, but too many.
        let one = event(":00010101T000000Z", "FREQ=DAILY;COUNT=40000");
        let many: String = (0..100).map(|n| one.replace("UID:a", &format!("UID:{n}"))).collect();
        assert_eq!(read(&many).notes.len(), 1);
    }

    #[test]
    fn a_full_feed_keeps_its_first_meetings() {
        // 480 a day in each series, the later days first.
        let list = |to: i32| (0..to).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
        let rule = format!("FREQ=DAILY;COUNT=480;BYHOUR={};BYMINUTE={}", list(24), list(20));
        let event = |n: usize, day: usize| {
            format!(
                "BEGIN:VEVENT\nUID:{n}\nSUMMARY:{day}\nDTSTART:202612{day}T000000Z\nRRULE:{rule}\nEND:VEVENT\n"
            )
        };
        let feed = read(&(0..12).map(|n| event(n, 29 - n / 6)).collect::<String>());
        assert_eq!(feed.events.len(), MAX_PER_FEED);
        assert!(feed.events.iter().all(|event| event.title != "29"));
        assert_eq!(feed.notes, [msg!("srcCapped", 1, MAX_PER_FEED)]);
    }

    #[test]
    fn nested_components_do_not_fill_the_stack() {
        for name in ["X", "VCALENDAR"] {
            let (open, close) = (format!("BEGIN:{name}\n"), format!("END:{name}\n"));
            let depth = 200_000;
            assert_eq!(read(&(open.repeat(depth) + &close.repeat(depth))).events.len(), 1);
            assert!(Component::parse(&open.repeat(depth)).children("VEVENT").next().is_none());
        }
    }

    #[test]
    fn a_copy_counts_while_it_is_new_and_reaches_far_enough() {
        let text = "BEGIN:VCALENDAR\r\nX-WR-CALNAME:Team\r\nBEGIN:VEVENT\r\nUID:a\r\nSUMMARY:Standup\r\n\
                    DTSTART:20260302T093000Z\r\nDTEND:20260302T100000Z\r\nLOCATION:https://zoom.us/j/1\r\n\
                    END:VEVENT\r\nEND:VCALENDAR\r\n";
        let now = 1_772_440_200;
        let window = (now - 3600, now + 86_400);
        let feed = read_text(text, 1, "ics-a", window).unwrap();
        let copy = to_copy(&feed, window, now);

        let again = from_copy(&copy, window, now + 299, 300).unwrap();
        assert_eq!(again.name, "Team");
        assert_eq!(json!(again.events), json!(feed.events));
        assert_eq!(again.events.len(), 1);

        assert!(from_copy(&copy, window, now + 300, 300).is_none(), "too old");
        assert!(from_copy(&copy, window, now - 1, 300).is_none(), "from the future");
        assert!(from_copy(&copy, (window.0, window.1 + 1), now, 300).is_none(), "ends too early");
        assert!(from_copy(&copy, (window.0 - 1, window.1), now, 300).is_none(), "starts too late");
        assert!(from_copy(&Value::Null, window, now, 300).is_none(), "a new feed");
    }
}
