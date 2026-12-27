//! Sends one notification, read as a JSON object from stdin so that no meeting
//! title shows up in a process list. Prints its id, or "gone" when the one to
//! replace is not on screen any more.

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead};
use std::path::Path;
use std::process::{self, ExitCode};
use std::thread;
use std::time::Duration;

use serde_json::Value;
use zbus::Variant;

use crate::config;

/// Omarchy's own sender: it passes Do Not Disturb for critical notifications.
const APP_NAME: &str = "omarchy-action";
/// Omarchy stamps a popup a moment after the service sent it.
const STAMP_SLACK_MS: i64 = 5000;

pub fn run() -> ExitCode {
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(30));
        process::exit(3);
    });
    let mut line = String::new();
    let payload = io::stdin().lock().read_line(&mut line).ok().and_then(|_| serde_json::from_str(&line).ok());
    let Some(payload) = payload.filter(Value::is_object) else {
        eprintln!("omeetingbar notify: expected one JSON object on stdin");
        return ExitCode::FAILURE;
    };
    let replaces = u32::try_from(payload["replaces_id"].as_i64().unwrap_or(0)).unwrap_or(0);
    let popups = config::home().join(".local/state/omarchy/notifications");
    #[expect(clippy::cast_possible_truncation, reason = "whole milliseconds")]
    let sent = payload["sent_ms"].as_f64().unwrap_or(0.0) as i64;
    if replaces > 0 && !is_on_screen(&popups, replaces, sent) {
        println!("gone");
        return ExitCode::SUCCESS;
    }
    match zbus::block_on(send(&payload, replaces)) {
        Ok(id) => {
            println!("{id}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            // The kind only: D-Bus errors can quote what was sent.
            let kind = match error {
                zbus::Error::MethodError(name, ..) => name.to_string(),
                _ => "D-Bus".into(),
            };
            eprintln!("omeetingbar notify: {kind}");
            ExitCode::from(2)
        }
    }
}

/// Omarchy keeps a file "<ms>-<id>.json" for each popup on screen. One older
/// than `since_ms` belongs to another notification: ids start at 1 again after a
/// restart. False only when the folder is there and all its files have such
/// names; anything else is a layout this does not know.
fn is_on_screen(popups: &Path, id: u32, since_ms: i64) -> bool {
    let Ok(entries) = fs::read_dir(popups) else { return true };
    let names = entries.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned());
    let stamps: Option<Vec<(i64, u32)>> = names
        .filter_map(|name| name.strip_suffix(".json").map(str::to_string))
        .map(|name| {
            let (stamp, id) = name.split_once('-')?;
            Some((stamp.parse().ok()?, id.parse().ok()?))
        })
        .collect();
    stamps.is_none_or(|stamps| {
        stamps
            .iter()
            .any(|(stamp, popup)| *popup == id && (since_ms <= 0 || *stamp >= since_ms - STAMP_SLACK_MS))
    })
}

async fn send(payload: &Value, replaces: u32) -> zbus::Result<u32> {
    let text = |key: &str| payload[key].as_str().unwrap_or_default();
    let urgency: u8 = match text("urgency") {
        "low" => 0,
        "normal" => 1,
        _ => 2,
    };
    let mut hints: HashMap<&str, Variant> = HashMap::from([("urgency", urgency.into())]);
    if !text("glyph").is_empty() {
        hints.insert("omarchy-glyph", text("glyph").into());
    }
    let words = payload["exec"].as_array().filter(|words| !words.is_empty());
    let click =
        words.filter(|words| words.iter().all(|word| word.as_str().is_some_and(|word| !word.is_empty())));
    if click.is_some() {
        hints.insert("omarchy-exec-argv", payload["exec"].to_string().into());
    }
    let expire = i32::try_from(payload["expire_ms"].as_i64().unwrap_or(-1)).unwrap_or(-1);
    let no_actions: [&str; 0] = [];

    let bus = zbus::connection::Builder::session().method_timeout(Duration::from_secs(5)).build().await?;
    let answer = bus
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(APP_NAME, replaces, "", text("summary"), text("body"), no_actions.as_slice(), hints, expire),
        )
        .await?;
    answer.body().deserialize()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_popup_is_found_by_its_id_and_time() {
        let popups = std::env::temp_dir().join(format!("omeetingbar-popups-{}", process::id()));
        assert!(is_on_screen(&popups, 7, 0));
        fs::create_dir_all(popups.join("history")).unwrap();
        fs::write(popups.join("100000-7.json"), "").unwrap();
        assert!(is_on_screen(&popups, 7, 0) && is_on_screen(&popups, 7, 104_000));
        assert!(!is_on_screen(&popups, 7, 200_000) && !is_on_screen(&popups, 8, 0));
        fs::write(popups.join("other.json"), "").unwrap();
        assert!(is_on_screen(&popups, 8, 0));
        fs::remove_dir_all(&popups).unwrap();
    }
}
