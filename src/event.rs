//! One meeting in the cache, and what decides which meetings are in it.

use std::collections::HashMap;
use std::fmt::Write as _;

use jiff::civil::{Date, DateTime};
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{SignedDuration, Timestamp, ToSpan};
use serde::Serialize;
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::config::Config;
use crate::msg;
use crate::text::{name_key, pick_join_url, provider_url, short, strip_bidi};

pub const MAX_EVENTS: usize = 512;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Event {
    pub id: String,
    /// "" for a meeting without one; the views word that in the UI language.
    pub title: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub declined: bool,
    pub url: String,
    pub calendar: String,
    pub location: String,
    pub calendar_uid: String,
    /// An all-day entry's days, the last one exclusive: its epochs are the
    /// midnights of the time zone it was written in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<Date>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_date: Option<Date>,
    /// Which rule found the link, for `--diagnose` only.
    #[serde(skip)]
    pub join_rule: &'static str,
}

/// What a source knows about a meeting.
#[derive(Default)]
pub struct Details<'a> {
    pub uid: &'a str,
    pub title: &'a str,
    pub location: &'a str,
    pub description: &'a str,
    pub conference: &'a str,
    pub google_conference: &'a str,
    pub calendar: &'a str,
    pub calendar_uid: &'a str,
    pub all_day: bool,
    pub declined: bool,
}

/// The part of an id that all occurrences share.
fn id_base(uid: &str, title: &str) -> Sha1 {
    let key = if uid.is_empty() { ["~", title] } else { ["", uid] };
    Sha1::new_with_prefix(key.concat())
}

/// The same for the same occurrence on every run, or the alert fires again.
fn occurrence_id(base: &Sha1, start: i64) -> String {
    let digest = base.clone().chain_update(format!("@{start}")).finalize();
    digest.iter().take(8).fold(String::new(), |mut id, byte| {
        let _ = write!(id, "{byte:02x}");
        id
    })
}

pub fn event_id(uid: &str, start: i64, title: &str) -> String {
    occurrence_id(&id_base(uid, title), start)
}

/// A meeting before it has a time. Its texts are read once, however often it
/// repeats.
pub struct Meeting {
    event: Event,
    id_base: Sha1,
}

impl Meeting {
    pub fn new(details: &Details) -> Self {
        let (url, join_rule) = pick_join_url(
            details.conference,
            details.google_conference,
            details.location,
            details.description,
        );
        let event = Event {
            id: String::new(),
            title: short(details.title, 200),
            start: 0,
            end: 0,
            all_day: details.all_day,
            declined: details.declined,
            url,
            calendar: short(details.calendar, 120),
            location: short(details.location, 200),
            calendar_uid: uid_key(details.calendar_uid),
            date: None,
            end_date: None,
            join_rule,
        };
        Meeting { event, id_base: id_base(details.uid, details.title) }
    }

    pub fn at(&self, start: i64, end: i64) -> Event {
        let end = end.max(start);
        let id = occurrence_id(&self.id_base, start);
        let date = |epoch: i64| self.event.all_day.then(|| nearest_local_date(epoch));
        Event { id, start, end, date: date(start), end_date: date(end), ..self.event.clone() }
    }
}

impl Event {
    pub fn new(details: &Details, start: i64, end: i64) -> Self {
        Meeting::new(details).at(start, end)
    }

    pub fn is_from_feed(&self) -> bool {
        self.calendar_uid.starts_with("ics-")
    }

    fn order(&self) -> (i64, &str) {
        (self.start, &self.id)
    }
}

pub fn uid_key(uid: &str) -> String {
    short(&uid.trim().to_lowercase(), 120)
}

pub fn sort(events: &mut [Event]) {
    events.sort_by(|a, b| a.order().cmp(&b.order()));
}

// --- local time -------------------------------------------------------------

/// The UTC time of a wall clock reading. The earlier one when the clock shows it
/// twice; one the clock skips counts on from before the jump.
pub fn wall_to_utc(zone: &TimeZone, wall: DateTime) -> DateTime {
    let offset = match zone.to_ambiguous_timestamp(wall).offset() {
        AmbiguousOffset::Unambiguous { offset } => offset,
        AmbiguousOffset::Gap { before, .. } | AmbiguousOffset::Fold { before, .. } => before,
    };
    wall.saturating_sub(SignedDuration::from_secs(offset.seconds().into()))
}

/// The epoch of a time in UTC.
pub fn epoch(utc: DateTime) -> i64 {
    utc.duration_since(TimeZone::UTC.to_datetime(Timestamp::UNIX_EPOCH)).as_secs()
}

pub fn timestamp(epoch: i64) -> Timestamp {
    Timestamp::from_second(epoch).unwrap_or_default()
}

pub fn local_epoch(wall: DateTime) -> i64 {
    epoch(wall_to_utc(&TimeZone::system(), wall))
}

pub fn midnight(date: Date) -> i64 {
    local_epoch(date.at(0, 0, 0, 0))
}

pub fn local_time(epoch: i64) -> DateTime {
    TimeZone::system().to_datetime(timestamp(epoch))
}

/// An end computed as start plus a day of seconds lands an hour short of
/// midnight on a 25-hour day.
fn nearest_local_date(epoch: i64) -> Date {
    local_time(epoch).saturating_add(SignedDuration::from_hours(12)).date()
}

/// The agenda's window: from today's midnight to the midnight after tomorrow,
/// the end exclusive. The look-ahead and the grace can only widen it.
pub fn window(config: &Config, now: i64) -> (i64, i64) {
    let today = local_time(now).date();
    let start = midnight(today).min(now - config.int("grace_seconds")).max(0);
    let end = midnight(today.saturating_add(2.days())).max(now + config.int("lookahead_minutes") * 60);
    (start, end)
}

// --- filters ----------------------------------------------------------------

/// What a cache held for a meeting without a title before 1.5.0. A blocklist
/// written against it must keep hiding such meetings.
const OLD_UNTITLED: [&str; 2] = ["(ohne Titel)", "(untitled)"];

/// Drops what the user never wants to see, merges the copies of a meeting that
/// sits in two calendars, and sorts. Finished and declined meetings stay: the
/// cache is the agenda, and Service.qml alone decides about alerts.
pub fn apply_filters(events: Vec<Event>, config: &Config, window_end: i64) -> Vec<Event> {
    let blocked: Vec<String> = config
        .list("title_blocklist")
        .into_iter()
        .map(|term| strip_bidi(term).to_lowercase())
        .filter(|term| !term.trim().is_empty())
        .collect();
    let excluded = config.excluded();
    let min_seconds = config.int("min_duration_minutes").saturating_mul(60);
    let is_blocked = |title: &str| {
        let title = title.to_lowercase();
        let old = OLD_UNTITLED.map(str::to_lowercase);
        let texts = if title.is_empty() { old.as_slice() } else { std::slice::from_ref(&title) };
        texts.iter().any(|text| blocked.iter().any(|term| text.contains(term)))
    };

    let mut kept: Vec<Event> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for event in events {
        if (config.flag("skip_all_day") && event.all_day)
            || excluded.contains(&name_key(&event.calendar))
            || excluded.contains(&event.calendar_uid)
            || is_blocked(&event.title)
            || (min_seconds > 0 && event.end - event.start < min_seconds)
            || event.start >= window_end
        {
            continue;
        }
        if let Some(&first) = seen.get(&event.id) {
            // Whichever copy came first: a decline on any of them counts, and
            // so does the first join link.
            let first = &mut kept[first];
            first.declined |= event.declined;
            if first.url.is_empty() {
                first.url = event.url;
            }
            continue;
        }
        seen.insert(event.id.clone(), kept.len());
        kept.push(event);
    }
    sort(&mut kept);
    kept
}

/// At most `limit` meetings, chosen by relevance: an earliest-first cut would
/// let a dense morning push out every meeting still ahead.
pub fn cap(events: Vec<Event>, now: i64, grace: i64, limit: usize) -> (Vec<Event>, bool) {
    if events.len() <= limit {
        return (events, false);
    }
    let (mut ahead, mut behind): (Vec<Event>, Vec<Event>) =
        events.into_iter().partition(|event| event.start >= now - grace);
    sort(&mut ahead);
    sort(&mut behind);
    behind.sort_by_key(|event| (event.end <= now, -event.end));
    let later = ahead.split_off(ahead.len().min(limit - limit / 4));
    let mut kept = ahead;
    kept.extend(behind);
    kept.truncate(limit);
    kept.extend(later);
    kept.truncate(limit);
    sort(&mut kept);
    (kept, true)
}

// --- the previous run -------------------------------------------------------

/// The meetings in a cache, checked field by field like fresh ones.
pub fn previous_events(cache: &Value) -> Vec<Event> {
    let mut events: Vec<Event> =
        cache["events"].as_array().into_iter().flatten().filter_map(stored_event).collect();
    sort(&mut events);
    events
}

fn stored_event(item: &Value) -> Option<Event> {
    let text = |key: &str| item[key].as_str().unwrap_or_default();
    let day = |key: &str| text(key).parse::<Date>().ok();
    let all_day = item["all_day"] == true;
    let mut start = item["start"].as_i64()?;
    let mut end = item["end"].as_i64().unwrap_or(start).max(start);
    let mut dates = None;
    if let (true, Some(first), Some(last)) = (all_day, day("date"), day("end_date")) {
        // Rebuilt in the current time zone, or a vacation covers two days
        // after a trip.
        let last = last.max(first);
        dates = Some((first, last));
        start = midnight(first);
        end = midnight(last).max(start);
    }
    let title = short(text("title"), 200);
    Some(Event {
        id: item["id"].as_str()?.to_string(),
        title: if OLD_UNTITLED.contains(&title.as_str()) { String::new() } else { title },
        start,
        end,
        all_day,
        declined: item["declined"] == true,
        url: provider_url(text("url")).to_string(),
        calendar: short(text("calendar"), 120),
        location: short(text("location"), 200),
        calendar_uid: uid_key(text("calendar_uid")),
        date: dates.map(|(first, _)| first),
        end_date: dates.map(|(_, last)| last),
        join_rule: "cache",
    })
}

/// The last known list for a run that failed, without what ended before the
/// window: a source that is down for days must not show last week.
pub fn stale_events(cache: &Value, config: &Config, window: (i64, i64)) -> Vec<Event> {
    let mut events = apply_filters(previous_events(cache), config, window.1);
    events.retain(|event| event.end >= window.0);
    events
}

// --- what a source answers --------------------------------------------------

/// A source's answer. `failure` names parts that could not be read, which is an
/// error only when nothing is left to show; `warnings` never are.
#[derive(Default)]
pub struct Reading {
    pub events: Vec<Event>,
    pub failure: String,
    pub warnings: Vec<String>,
    /// The last refresh over the network that was tried, and the last that
    /// worked.
    pub refreshed_at: i64,
    pub refresh_ok_at: i64,
    /// When the sources that worked want to be asked again.
    pub due: Option<i64>,
    /// A source failed and is to be asked again soon.
    pub retry: bool,
}

/// A source with nothing trustworthy to show. `keep_stale` is false for a state
/// the user chose, such as no account: the last known list must go then.
#[derive(Debug)]
pub struct SourceError {
    pub message: String,
    pub keep_stale: bool,
}

pub fn carried(count: usize) -> String {
    if count == 1 { msg!("carriedOne") } else { msg!("carried", count) }
}
