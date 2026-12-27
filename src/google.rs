//! Google Calendar over its REST API. Google expands recurring meetings itself
//! and names the user among the attendees.
//!
//! The network is asked every `refresh_seconds`. In between, and while it is
//! down, runs read the local copy in `google.json` beside the cache.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDate};
use serde_json::{Value, json};
use ureq::Agent;

use crate::config::Config;
use crate::event::{Details, Event, Reading, SourceError, midnight, previous_events, uid_key};
use crate::http::{self, Failure};
use crate::login::{self, LoginError};
use crate::text::{human_delta, name_key};
use crate::{cache, msg};

pub const STATE_FILE: &str = "google.json";

const API: &str = "https://www.googleapis.com/calendar/v3";
/// For all requests together; see `feeds::BUDGET`.
const BUDGET: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_PER_CALENDAR: usize = 2000;
/// Refreshes failing for this long mean the user has to be told.
const STALE_SECONDS: i64 = 1800;
const EVENT_FIELDS: &str = "nextPageToken,items(iCalUID,status,eventType,summary,location,\
    description,start,end,hangoutLink,conferenceData/entryPoints(entryPointType,uri),\
    attendees(self,responseStatus))";

pub struct Calendar {
    pub uid: String,
    pub name: String,
    pub events: Vec<Event>,
}

/// What the network answered.
#[derive(Default)]
pub struct Fetched {
    pub calendars: Vec<Calendar>,
    /// Calendars that could not be read: place in the list,
    /// uid and reason.
    pub failed: Vec<(usize, String, String)>,
    /// Accounts whose list of calendars could not be read.
    pub lost_accounts: Vec<String>,
    pub sign_in: bool,
    pub capped: Vec<usize>,
    pub excluded: usize,
}

struct Listed {
    id: String,
    name: String,
}

/// Every calendar of the account, ticked in Google Calendar or not, as GNOME
/// shows them too: a meeting that is missing is worse than one too many. Google
/// leaves out those that are hidden from the list.
fn parse_list(answer: &Value) -> Vec<Listed> {
    let items = answer["items"].as_array().into_iter().flatten();
    items
        .filter_map(|item| {
            let name = item["summaryOverride"].as_str().or(item["summary"].as_str());
            Some(Listed { id: item["id"].as_str()?.to_string(), name: name.unwrap_or_default().to_string() })
        })
        .collect()
}

/// Every calendar from `window.0` to `window.1`.
pub fn fetch(excluded: &BTreeSet<String>, window: (i64, i64)) -> Result<Fetched, LoginError> {
    let started = Instant::now();
    let agent = http::agent();
    let access = login::access(&agent, false)?;
    let fetched = fetch_with(&agent, access.tokens, excluded, window, started)?;
    if fetched.sign_in && access.is_kept {
        // Google can end a token early. Only a new one tells whether the user
        // has to sign in.
        let access = login::access(&agent, true)?;
        return fetch_with(&agent, access.tokens, excluded, window, started);
    }
    Ok(fetched)
}

fn fetch_with(
    agent: &Agent,
    tokens: Vec<Result<String, LoginError>>,
    excluded: &BTreeSet<String>,
    window: (i64, i64),
    started: Instant,
) -> Result<Fetched, LoginError> {
    if tokens.is_empty() {
        return Err(LoginError::NoAccount);
    }
    let left = || BUDGET.saturating_sub(started.elapsed()).min(REQUEST_TIMEOUT);
    let mut out = Fetched::default();
    let mut seen = BTreeSet::new();
    let mut place = 0;
    for token in tokens {
        let listed = token.and_then(|token| {
            let query = [("maxResults", "250"), ("fields", "items(id,summary,summaryOverride)")];
            let answer =
                http::get_json(agent, &format!("{API}/users/me/calendarList"), &query, &token, left());
            Ok((answer.map_err(refused)?, token))
        });
        let (list, token) = match listed {
            Ok(listed) => listed,
            Err(error) => {
                out.sign_in |= matches!(error, LoginError::SignIn);
                out.lost_accounts.push(match error {
                    LoginError::Failed(detail) => detail,
                    _ => "HTTP 401".into(),
                });
                continue;
            }
        };
        for Listed { id, name } in parse_list(&list) {
            place += 1;
            let uid = uid_key(&id);
            // Two accounts can share a calendar.
            if !seen.insert(uid.clone()) {
                continue;
            }
            if excluded.contains(&uid) || excluded.contains(&name_key(&name)) {
                out.excluded += 1;
                continue;
            }
            match read_calendar(agent, &token, &id, window, left()) {
                Ok(answer) => {
                    let events: Vec<Event> = answer["items"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|item| to_event(item, &name, &uid))
                        .collect();
                    if answer["nextPageToken"].is_string() {
                        out.capped.push(place);
                    }
                    out.calendars.push(Calendar { uid, name, events });
                }
                Err(error) => {
                    out.sign_in |= matches!(error, Failure::Status(401));
                    out.failed.push((place, uid, error.describe()));
                }
            }
        }
    }
    Ok(out)
}

fn refused(failure: Failure) -> LoginError {
    match failure {
        Failure::Status(401) => LoginError::SignIn,
        failure => LoginError::Failed(failure.describe()),
    }
}

fn read_calendar(
    agent: &Agent,
    token: &str,
    id: &str,
    window: (i64, i64),
    timeout: Duration,
) -> Result<Value, Failure> {
    if timeout < Duration::from_secs(1) {
        return Err(Failure::Timeout);
    }
    let time = |epoch: i64| {
        DateTime::from_timestamp(epoch, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string()
    };
    let query = [
        ("singleEvents", "true"),
        ("orderBy", "startTime"),
        ("timeMin", &time(window.0)),
        ("timeMax", &time(window.1)),
        ("maxResults", &MAX_PER_CALENDAR.to_string()),
        // A meeting with more attendees names only the user then.
        ("maxAttendees", "1"),
        ("fields", EVENT_FIELDS),
    ];
    http::get_json(agent, &format!("{API}/calendars/{}/events", login::encode(id)), &query, token, timeout)
}

fn to_event(item: &Value, calendar: &str, uid: &str) -> Option<Event> {
    // Where someone works that day is no meeting.
    if item["status"] == "cancelled" || item["eventType"] == "workingLocation" {
        return None;
    }
    let text = |key: &str| item[key].as_str().unwrap_or_default();
    let time = |key: &str| {
        let value = &item[key];
        let day = value["date"].as_str().and_then(|day| day.parse::<NaiveDate>().ok());
        let moment = || DateTime::parse_from_rfc3339(value["dateTime"].as_str()?).ok();
        day.map(midnight).or_else(|| moment().map(|moment| moment.timestamp()))
    };
    let start = time("start")?;
    let entries = item["conferenceData"]["entryPoints"].as_array();
    let video = entries.into_iter().flatten().find(|entry| entry["entryPointType"] == "video");
    let declined = item["attendees"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|attendee| attendee["self"] == true && attendee["responseStatus"] == "declined");
    let details = Details {
        uid: text("iCalUID"),
        title: text("summary"),
        location: text("location"),
        description: text("description"),
        conference: video.and_then(|entry| entry["uri"].as_str()).unwrap_or_default(),
        google_conference: text("hangoutLink"),
        calendar,
        calendar_uid: uid,
        all_day: item["start"]["date"].is_string(),
        declined,
    };
    Some(Event::new(&details, start, time("end").unwrap_or(start)))
}

// --- the local copy ---------------------------------------------------------

#[derive(Default)]
struct State {
    tried_at: i64,
    ok_at: i64,
    sign_in_at: i64,
    /// How far the copy reaches.
    until: i64,
    /// What was left out of it on the user's wish.
    excluded: BTreeSet<String>,
    calendars: Vec<Calendar>,
}

impl State {
    fn load(path: &Path, now: i64) -> Self {
        let saved = cache::load(path);
        let stamp = |key: &str| {
            // One in the future means the clock went back since.
            let stamp = saved[key].as_i64().unwrap_or(0);
            if stamp <= now { stamp } else { now - 1 }
        };
        let list = |key: &str| saved[key].as_array().into_iter().flatten();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        State {
            tried_at: saved["tried_at"].as_i64().unwrap_or(0),
            ok_at: stamp("ok_at"),
            sign_in_at: stamp("sign_in_at"),
            until: saved["until"].as_i64().unwrap_or(0),
            excluded: list("excluded").map(text).collect(),
            calendars: list("calendars")
                .map(|calendar| Calendar {
                    uid: text(&calendar["uid"]),
                    name: text(&calendar["name"]),
                    events: previous_events(calendar),
                })
                .collect(),
        }
    }

    fn save(&self, path: &Path) {
        let calendars: Vec<Value> = self
            .calendars
            .iter()
            .map(|calendar| json!({"uid": calendar.uid, "name": calendar.name, "events": calendar.events}))
            .collect();
        let state = json!({
            "tried_at": self.tried_at,
            "ok_at": self.ok_at,
            "sign_in_at": self.sign_in_at,
            "until": self.until,
            "excluded": self.excluded,
            "calendars": calendars,
        });
        // Without the copy, the next run asks Google again.
        let _ = cache::write(path, &state);
    }

    fn is_due(&self, config: &Config, now: i64, window_end: i64) -> bool {
        let age = now - self.tried_at;
        let is_fresh = (0..config.int("refresh_seconds")).contains(&age);
        !is_fresh
            || self.tried_at != self.ok_at
            || self.until < window_end
            || self.excluded != config.excluded()
    }

    /// Takes over what the network answered; what it could not answer stays as
    /// it was. Returns the parts that have no earlier copy either.
    fn update(&mut self, fetched: Fetched, now: i64, warnings: &mut Vec<String>) -> Vec<String> {
        let mut missing = Vec::new();
        let (failed, lost) = (fetched.failed.len(), fetched.lost_accounts.len());
        let read = fetched.calendars.len();
        let old = std::mem::take(&mut self.calendars);
        for (place, uid, detail) in &fetched.failed {
            if !old.iter().any(|calendar| calendar.uid == *uid) {
                missing.push(format!("{} ({detail})", msg!("calendarLabel", place)));
            }
        }
        if old.is_empty() {
            missing.extend(fetched.lost_accounts.iter().map(|detail| msg!("googleUnreachable", detail)));
        }
        self.calendars = fetched.calendars;
        for calendar in old {
            let is_known = self.calendars.iter().any(|known| known.uid == calendar.uid);
            let is_failed = fetched.failed.iter().any(|(_, uid, _)| *uid == calendar.uid);
            // Which account a calendar came from is not kept, so while one is
            // out of reach none is dropped.
            if !is_known && (is_failed || lost > 0) {
                self.calendars.push(calendar);
            }
        }
        if failed + lost == 0 || read > 0 {
            self.ok_at = now;
        }
        if read > 0 && failed + lost > 0 {
            warnings.push(msg!("syncPartial", failed + lost, read + failed + lost));
        }
        warnings.extend(
            fetched
                .capped
                .iter()
                .map(|place| msg!("calCapped", msg!("calendarLabel", place), MAX_PER_CALENDAR)),
        );
        self.sign_in_at = if fetched.sign_in {
            now
        } else if self.ok_at == now {
            0
        } else {
            self.sign_in_at
        };
        missing
    }
}

/// `keep` is false for runs that must not write anything.
pub fn read(
    config: &Config,
    window: (i64, i64),
    now: i64,
    state_path: &Path,
    force: bool,
    keep: bool,
) -> Result<Reading, SourceError> {
    let mut state = State::load(state_path, now);
    let mut reading = Reading::default();
    let mut missing = Vec::new();
    if force || state.is_due(config, now, window.1) {
        state.tried_at = now;
        // The window moves on until the next refresh.
        let until = window.1 + config.int("refresh_seconds").min(86_400) + 900;
        match fetch(&config.excluded(), (window.0, until)) {
            Ok(fetched) => {
                missing = state.update(fetched, now, &mut reading.warnings);
                state.excluded = config.excluded();
                state.until = until;
            }
            Err(LoginError::NoAccount) => {
                if keep {
                    let _ = std::fs::remove_file(state_path);
                }
                let message = msg!("noGoogleAccount", login::LOGIN_COMMAND, login::GOA_DIALOG);
                return Err(SourceError { message, keep_stale: false });
            }
            Err(LoginError::SignIn) => state.sign_in_at = now,
            Err(LoginError::Failed(detail)) => missing.push(detail),
        }
        if keep {
            state.save(state_path);
        }
    }
    if state.sign_in_at > 0 {
        reading.warnings.push(msg!("syncSignIn", login::place()));
    }
    if state.ok_at == 0 {
        missing.extend(reading.warnings);
        return Err(SourceError { message: missing.join("; "), keep_stale: true });
    }
    if state.calendars.is_empty() && missing.is_empty() && state.excluded.is_empty() {
        return Err(SourceError { message: msg!("noEnabledCalendar"), keep_stale: false });
    }
    // On every run, for as long as the last attempt is newer than the last one
    // that worked.
    if state.tried_at > state.ok_at {
        reading.warnings.push(msg!("syncFailed"));
    }
    if now - state.ok_at > STALE_SECONDS.max(config.int("refresh_seconds")) {
        reading.warnings.push(msg!("syncStale", human_delta(now - state.ok_at)));
    }
    if !missing.is_empty() && state.tried_at == state.ok_at {
        reading.failure = msg!("partialFailure", missing.join("; "));
    }
    reading.events = state.calendars.into_iter().flat_map(|calendar| calendar.events).collect();
    reading.retry = state.tried_at != state.ok_at;
    reading.due = (!reading.retry).then(|| state.ok_at + config.refresh_pause());
    reading.refreshed_at = state.tried_at;
    reading.refresh_ok_at = state.ok_at;
    Ok(reading)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn google_events_become_cache_entries() {
        let item = json!({
            "iCalUID": "u1@google.com", "status": "confirmed", "summary": " Weekly\n sync ",
            "start": {"dateTime": "2026-03-02T09:30:00+01:00"}, "end": {"dateTime": "2026-03-02T09:00:00Z"},
            "hangoutLink": "https://meet.google.com/abc-defg-hij",
            "conferenceData": {"entryPoints": [
                {"entryPointType": "phone", "uri": "tel:+1"},
                {"entryPointType": "video", "uri": "https://example.zoom.us/j/1"}]},
            "attendees": [{"self": true, "responseStatus": "declined"}]
        });
        let event = to_event(&item, "Work", "work@example.com").unwrap();
        assert_eq!((event.start, event.end), (1_772_440_200, 1_772_442_000));
        assert_eq!(event.title, "Weekly sync");
        assert_eq!(event.url, "https://example.zoom.us/j/1");
        assert_eq!(event.id, crate::event::event_id("u1@google.com", 1_772_440_200, ""));
        assert!(event.declined && !event.all_day);
    }

    #[test]
    fn only_the_users_own_decline_counts() {
        let mut item = json!({
            "iCalUID": "u", "start": {"date": "2026-03-02"}, "end": {"date": "2026-03-04"},
            "attendees": [{"responseStatus": "declined"}]
        });
        let event = to_event(&item, "", "").unwrap();
        assert!(event.all_day && !event.declined);
        assert_eq!(event.end_date.unwrap().to_string(), "2026-03-04");
        item["eventType"] = json!("workingLocation");
        assert!(to_event(&item, "", "").is_none());
    }

    #[test]
    fn calendars_that_are_not_ticked_in_google_count_too() {
        let list = json!({"items": [
            {"id": "me@example.com", "summary": "me@example.com", "primary": true},
            {"id": "a", "summary": "A", "summaryOverride": "Team", "selected": true},
            {"id": "b", "summary": "B"}]});
        let names: Vec<String> = parse_list(&list).into_iter().map(|listed| listed.name).collect();
        assert_eq!(names, ["me@example.com", "Team", "B"]);
    }

    fn calendar(uid: &str, titles: &[&str]) -> Calendar {
        let event = |title: &&str| Event::new(&Details { uid: title, title, ..Details::default() }, 100, 200);
        Calendar { uid: uid.into(), name: uid.into(), events: titles.iter().map(event).collect() }
    }

    #[test]
    fn a_calendar_that_fails_keeps_its_last_events() {
        let mut state = State {
            ok_at: 50,
            calendars: vec![calendar("a", &["old"]), calendar("gone", &["x"])],
            ..State::default()
        };
        let fetched = Fetched {
            calendars: vec![calendar("b", &["new"])],
            failed: vec![(1, "a".into(), "HTTP 500".into()), (3, "c".into(), "HTTP 500".into())],
            ..Fetched::default()
        };
        let mut warnings = Vec::new();
        let missing = state.update(fetched, 60, &mut warnings);
        let uids: Vec<&str> = state.calendars.iter().map(|calendar| calendar.uid.as_str()).collect();
        assert_eq!(uids, ["b", "a"]);
        assert_eq!((missing.len(), warnings.len(), state.ok_at), (1, 1, 60));
    }

    #[test]
    fn a_failed_account_drops_nothing_and_asks_for_the_login() {
        let mut state = State { ok_at: 50, calendars: vec![calendar("a", &["old"])], ..State::default() };
        let fetched = Fetched { lost_accounts: vec!["HTTP 401".into()], sign_in: true, ..Fetched::default() };
        assert_eq!(state.update(fetched, 60, &mut Vec::new()).len(), 0);
        assert_eq!((state.calendars.len(), state.ok_at, state.sign_in_at), (1, 50, 60));
        state.update(
            Fetched { calendars: vec![calendar("a", &[])], ..Fetched::default() },
            70,
            &mut Vec::new(),
        );
        assert_eq!((state.calendars[0].events.len(), state.ok_at, state.sign_in_at), (0, 70, 0));
    }
}
