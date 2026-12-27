//! Compares this program with the Python original it replaces.
//! `tests/fixtures/original.json` holds the original's answers to invented
//! input, recorded in the time zone Europe/Berlin and in English.

use std::fs;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde_json::{Map, Value, json};

use crate::config::{Config, settings_of};
use crate::event::{self, Event, apply_filters, cap, event_id, previous_events, sort};
use crate::{feeds, lang, text};

/// The language is one for the whole program, and tests run side by side.
static LANGUAGE: Mutex<()> = Mutex::new(());

fn recorded(part: &str) -> (Value, MutexGuard<'static, ()>) {
    assert_eq!(
        event::midnight("2026-07-01".parse().unwrap()),
        1_782_856_800,
        "run the tests with TZ=Europe/Berlin"
    );
    let guard = LANGUAGE.lock().unwrap_or_else(PoisonError::into_inner);
    lang::choose("en");
    let mut all: Value = serde_json::from_str(include_str!("../tests/fixtures/original.json")).unwrap();
    (all[part].take(), guard)
}

fn rows(part: &Value) -> &Vec<Value> {
    part.as_array().unwrap()
}

/// A config with `values` over the defaults.
fn config(values: &Value) -> Config {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let folder = std::env::temp_dir().join(format!("omeetingbar-test-{}-{count}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("omeetingbar.json");
    let text = values.as_str().map_or_else(|| values.to_string(), str::to_string);
    fs::write(&path, text).unwrap();
    let config = Config::load(&path, &json!({}));
    fs::remove_dir_all(&folder).unwrap();
    config
}

fn without_nulls(event: &Event) -> Value {
    serde_json::to_value(event).unwrap()
}

/// The original's entry without its private fields.
fn original(event: &Value) -> Value {
    let fields = event.as_object().unwrap().iter().filter(|(key, _)| !key.starts_with('_'));
    Value::Object(fields.map(|(key, value)| (key.clone(), value.clone())).collect::<Map<_, _>>())
}

#[test]
fn join_links() {
    let (cases, _guard) = recorded("join");
    for case in rows(&cases) {
        let given: Vec<&str> = rows(&case[0]).iter().map(|text| text.as_str().unwrap()).collect();
        let (url, rule) = text::pick_join_url(given[0], given[1], given[2], given[3]);
        assert_eq!(json!([url, rule]), case[1], "{given:?}");
    }
}

#[test]
fn texts_and_ids() {
    let (cases, guard) = recorded("short");
    for case in rows(&cases) {
        let limit = usize::try_from(case[1].as_u64().unwrap()).unwrap();
        assert_eq!(text::short(case[0].as_str().unwrap(), limit), case[2].as_str().unwrap());
    }
    drop(guard);
    let (cases, guard) = recorded("delta");
    for case in rows(&cases) {
        assert_eq!(text::human_delta(case[0].as_i64().unwrap()), case[1].as_str().unwrap());
    }
    drop(guard);
    let (cases, _guard) = recorded("ids");
    for case in rows(&cases) {
        let id = event_id(case[0].as_str().unwrap(), case[1].as_i64().unwrap(), case[2].as_str().unwrap());
        assert_eq!(id, case[3].as_str().unwrap());
    }
}

#[test]
fn configs() {
    let (cases, _guard) = recorded("config");
    let folder = std::env::temp_dir().join(format!("omeetingbar-config-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("omeetingbar.json");
    let mut wrong = Vec::new();
    for case in rows(&cases) {
        fs::write(&path, case["file"].as_str().unwrap()).unwrap();
        lang::choose("en");
        let config = Config::load(&path, &case["cache"]);
        let mut compare = |what: &str, ours: Value, theirs: &Value| {
            if ours != *theirs {
                wrong.push(format!("{} {what}\n  ours   {ours}\n  theirs {theirs}", case["file"]));
            }
        };
        // Only the original's service used this one.
        let without_interval = |mut values: Value| {
            values.as_object_mut().unwrap().remove("fetch_interval_seconds");
            values
        };
        compare("values", without_interval(config.all()), &case["values"]);
        compare("settings", without_interval(Value::Object(config.settings.clone())), &case["settings"]);
        compare("broken", json!(config.broken), &case["broken"]);
        // The two JSON readers put an error at slightly different places.
        let place = |warning: &str| match (warning.find(" ("), warning.find(") –")) {
            (Some(start), Some(end)) => format!("{}{}", &warning[..start], &warning[end..]),
            _ => warning.to_string(),
        };
        compare("warning", json!(place(&config.warning)), &json!(place(case["warning"].as_str().unwrap())));
        assert!(!settings_of(&json!({"settings": config.settings})).contains_key("ics_urls"));
    }
    fs::remove_dir_all(&folder).unwrap();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn filters() {
    let (part, _guard) = recorded("filters");
    let events = previous_order(&part["events"]);
    for case in rows(&part["cases"]) {
        let kept = apply_filters(events.clone(), &config(&case["config"]), case["end"].as_i64().unwrap());
        let kept: Vec<Value> =
            kept.iter().map(|event| json!([event.id, event.declined, event.url])).collect();
        assert_eq!(json!(kept), case["ids"], "{}", case["config"]);
    }
}

/// Stored events one by one, so that they keep the order of the list.
fn previous_order(events: &Value) -> Vec<Event> {
    rows(events).iter().flat_map(|event| previous_events(&json!({"events": [event]}))).collect()
}

#[test]
fn the_cap_keeps_what_matters() {
    let (part, _guard) = recorded("cap");
    for case in rows(&part["cases"]) {
        let limit = usize::try_from(case["limit"].as_u64().unwrap()).unwrap();
        let now = part["now"].as_i64().unwrap();
        let (kept, capped) =
            cap(previous_order(&case["events"]), now, case["grace"].as_i64().unwrap(), limit);
        let mut ids: Vec<&str> = kept.iter().map(|event| event.id.as_str()).collect();
        let mut theirs: Vec<&str> = rows(&case["ids"]).iter().map(|id| id.as_str().unwrap()).collect();
        if !capped {
            ids.sort_unstable();
            theirs.sort_unstable();
        }
        assert_eq!((ids, capped), (theirs, case["capped"].as_bool().unwrap()));
    }
}

#[test]
fn windows() {
    let (cases, _guard) = recorded("window");
    for case in rows(&cases) {
        let (start, end) = event::window(&config(&case["config"]), case["now"].as_i64().unwrap());
        assert_eq!(json!([start, end]), case["window"], "{case}");
    }
}

#[test]
fn caches_of_earlier_runs() {
    let (part, _guard) = recorded("previous");
    let ours: Vec<Value> = previous_events(&part["cache"]).iter().map(without_nulls).collect();
    assert_eq!(json!(ours), part["events"]);
}

#[test]
fn feeds_of_every_kind() {
    let (cases, _guard) = recorded("ics");
    let key = feeds::feed_key("https://example.com/feed.ics");
    let mut wrong = Vec::new();
    for case in rows(&cases) {
        // Two mistakes of the original are not repeated; see the test below.
        if case["name"] == "plain utc" || case["name"] == "count minus" {
            continue;
        }
        let window = (case["window"][0].as_i64().unwrap(), case["window"][1].as_i64().unwrap());
        let feed = feeds::read_text(case["text"].as_str().unwrap(), 1, &key, window).unwrap();
        let mut events = feed.events;
        sort(&mut events);
        let mut ours: Vec<Value> = events.iter().map(without_nulls).collect();
        let mut theirs: Vec<Value> = rows(&case["result"]["events"]).iter().map(original).collect();
        for list in [&mut ours, &mut theirs] {
            list.sort_by_key(|event| (event["start"].as_i64(), event.to_string()));
        }
        let mut notes = [feed.notes, feed.trouble].concat();
        notes.sort();
        if json!(ours) != json!(theirs) || json!(notes) != case["result"]["notes"] {
            let only = |a: &[Value], b: &[Value]| -> Vec<String> {
                let extra = a.iter().filter(|event| !b.contains(event));
                extra
                    .take(3)
                    .map(|e| format!("{} {}..{} {}", e["title"], e["start"], e["end"], e["calendar"]))
                    .collect()
            };
            wrong.push(format!(
                "{}: {} ours, {} theirs\n  only ours   {:?}\n  only theirs {:?}\n  notes {notes:?} / {}",
                case["name"],
                ours.len(),
                theirs.len(),
                only(&ours, &theirs),
                only(&theirs, &ours),
                case["result"]["notes"],
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} differ\n{}",
        wrong.len(),
        rows(&cases).len(),
        wrong[..wrong.len().min(25)].join("\n")
    );
}

#[test]
fn where_the_original_was_wrong() {
    let (cases, _guard) = recorded("ics");
    let read = |name: &str| {
        let case = rows(&cases).iter().find(|case| case["name"] == name).unwrap();
        let window = (case["window"][0].as_i64().unwrap(), case["window"][1].as_i64().unwrap());
        feeds::read_text(case["text"].as_str().unwrap(), 1, "ics-x", window).unwrap()
    };
    // It showed the feed "Feed, one" as "Feed\\, one".
    let feed = read("plain utc");
    assert_eq!((feed.name.as_str(), feed.events[0].title.as_str()), ("Feed, one", "A, b; c d \\ e"));
    // It dropped a series with COUNT=-1, which some calendars write for "no end".
    let feed = read("count minus");
    assert_eq!((feed.events.len(), feed.trouble.len()), (5, 0));
}
