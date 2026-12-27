//! The test meeting of `--in-seconds`, the only way to try the real alert from
//! end to end. It lives in a file of its own, because the service runs the
//! fetcher again every minute and each run rewrites the cache.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::cache;
use crate::event::{Details, Event, event_id, sort};
use crate::msg;
use crate::text::clean_url;

const UID: &str = "omeetingbar-inject";
const URL: &str = "https://meet.google.com/tst-test-tst";
pub const TEST_CALENDAR: &str = "Test";

/// Next to the cache, so `--out` moves both.
pub fn path_beside(cache: &Path) -> PathBuf {
    cache.with_file_name("inject.json")
}

pub fn arm(path: &Path, now: i64, in_seconds: i64) -> io::Result<()> {
    let start = now + in_seconds;
    let marker = json!({
        "id": event_id(UID, start, ""),
        "title": msg!("injectTitle"),
        "start": start,
        "end": start + 1800,
        "url": URL,
    });
    cache::write(path, &marker)
}

/// The armed meeting. Its file goes once the alert can no longer come.
pub fn load(path: &Path, now: i64, grace: i64) -> Option<Event> {
    let marker = cache::load(path);
    let Some(start) = marker["start"].as_i64().filter(|start| now - start <= grace) else {
        let _ = fs::remove_file(path);
        return None;
    };
    let text = |key: &str| marker[key].as_str().filter(|text| !text.is_empty());
    let title = text("title").map_or_else(|| msg!("injectTitle"), str::to_string);
    let details = Details {
        uid: UID,
        title: &title,
        location: &msg!("injectLocation"),
        calendar: TEST_CALENDAR,
        ..Details::default()
    };
    let mut event = Event::new(&details, start, marker["end"].as_i64().unwrap_or(start));
    event.url = clean_url(text("url").unwrap_or_default()).to_string();
    event.join_rule = "inject";
    if let Some(id) = text("id") {
        event.id = id.to_string();
    }
    Some(event)
}

/// Adds it to the list, whatever the user's filters say; only the window counts.
pub fn merge(events: &mut Vec<Event>, armed: Event, window_end: i64) -> Option<String> {
    events.retain(|event| event.id != armed.id);
    if armed.start >= window_end {
        return Some(msg!("injectOutsideWindow"));
    }
    events.push(armed);
    sort(events);
    None
}
