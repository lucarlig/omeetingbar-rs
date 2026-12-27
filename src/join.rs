//! Opens a meeting: `omeetingbar join EVENT_ID [GRACE_SECONDS]` from a
//! notification, `omeetingbar join --url URL` from the agenda and the alert.
//!
//! A notification carries the id only, so no link reaches a command line or
//! Omarchy's notification history before the browser starts with it. Once the
//! meeting is over, gone or declined, a click does nothing.

use std::env;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use serde_json::Value;

use crate::config::{self, Config};
use crate::{cache, text};

pub fn run(args: &[String], now: i64) -> ExitCode {
    let url = match args {
        [flag, url, ..] if flag == "--url" => url.clone(),
        [id, rest @ ..] => {
            let cache = cache::load(&cache::runtime_dir().join("events.json"));
            let grace = rest.first().and_then(|grace| grace.parse().ok());
            let grace = grace.filter(|grace| (0..=3600).contains(grace)).unwrap_or(300);
            let skip_declined = || Config::load(&config::default_path(), &cache).flag("skip_declined");
            url_of(&cache, id, grace, now, skip_declined).unwrap_or_default()
        }
        [] => String::new(),
    };
    open(&url)
}

fn url_of(cache: &Value, id: &str, grace: i64, now: i64, skip_declined: impl Fn() -> bool) -> Option<String> {
    let event = cache["events"].as_array()?.iter().find(|event| event["id"] == id)?;
    let (start, end) = (event["start"].as_i64()?, event["end"].as_i64()?);
    // Without a real end it stays open as long as the service shows its toast.
    let end = if end > start { end } else { start + grace };
    let is_off = event["declined"] == true && skip_declined();
    (now < end && !is_off).then(|| event["url"].as_str().map(str::to_string))?
}

/// The last step before a launcher that takes options, so the link is checked
/// once more.
fn is_safe(url: &str) -> bool {
    url.strip_prefix("https://").is_some_and(|rest| !rest.is_empty())
        && !url.contains(|c| text::is_space(c) || c == '\\')
}

/// The address to open, and whether it belongs to the Teams web app. An invite
/// opened in the installed app keeps the app's own window when it travels behind
/// the app's address.
fn target(url: &str) -> (String, bool) {
    let rest = &url["https://".len()..];
    let (authority, route) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = authority.to_ascii_lowercase();
    match host.strip_suffix(":443").unwrap_or(&host) {
        "teams.microsoft.com" | "teams.cloud.microsoft" => {
            let is_invite = ["/meet/", "/l/meetup-join/"]
                .iter()
                .any(|start| route.strip_prefix(start).is_some_and(|rest| !rest.is_empty()));
            let url = if is_invite {
                format!("https://{authority}/?meetingjoin=true#{route}")
            } else {
                url.to_string()
            };
            (url, true)
        }
        "teams.live.com" => (url.to_string(), true),
        _ => (url.to_string(), false),
    }
}

/// A program of the user's own that takes Teams links first, for example to hand
/// them to a window that is open already.
fn teams_handoff() -> PathBuf {
    let base = env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()).map(PathBuf::from);
    base.unwrap_or_else(|| config::home().join(".config")).join("omarchy/teams-meeting/teams-meeting-handoff")
}

fn open(url: &str) -> ExitCode {
    if !is_safe(url) {
        return ExitCode::SUCCESS;
    }
    let (url, is_teams) = target(url);
    let taken =
        is_teams && Command::new(teams_handoff()).arg(&url).status().is_ok_and(|status| status.success());
    if taken {
        return ExitCode::SUCCESS;
    }
    let launcher = if is_teams { "omarchy-launch-webapp" } else { "omarchy-launch-browser" };
    let error = Command::new(launcher).arg(&url).exec();
    eprintln!("omeetingbar join: {launcher}: {}", error.kind());
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn teams_invites_open_in_the_web_app() {
        let opened = |url: &str| target(url);
        let invite = "https://teams.microsoft.com/l/meetup-join/19%3a?context=%7b%7d";
        let expected = "https://teams.microsoft.com/?meetingjoin=true#/l/meetup-join/19%3a?context=%7b%7d";
        assert_eq!(opened(invite), (expected.into(), true));
        assert_eq!(
            opened("https://TEAMS.cloud.microsoft:443/meet/1?p=x"),
            ("https://TEAMS.cloud.microsoft:443/?meetingjoin=true#/meet/1?p=x".into(), true)
        );
        for same in ["https://teams.microsoft.com/meet/", "https://teams.live.com/meet/1"] {
            assert_eq!(opened(same), (same.into(), true));
        }
        for browser in ["https://meet.google.com/a", "https://teams.microsoft.com.evil.example/meet/1"] {
            assert_eq!(opened(browser), (browser.into(), false));
        }
    }

    #[test]
    fn unsafe_links_are_not_opened() {
        assert!(is_safe("https://meet.google.com/a"));
        for url in ["", "https://", "http://a", "--flag", "https://a b", "https://a\\b", "https://a\nb"] {
            assert!(!is_safe(url), "{url:?}");
        }
    }

    #[test]
    fn a_click_works_until_the_meeting_is_over() {
        let cache = json!({"events": [
            {"id": "a", "start": 100, "end": 200, "url": "https://x/a"},
            {"id": "b", "start": 100, "end": 100, "url": "https://x/b"},
            {"id": "c", "start": 100, "end": 200, "url": "https://x/c", "declined": true}]});
        let url = |id: &str, now: i64, skip: bool| url_of(&cache, id, 50, now, || skip);
        assert_eq!(url("a", 10, true).as_deref(), Some("https://x/a"));
        assert_eq!(url("a", 200, true), None);
        assert!(url("b", 149, true).is_some() && url("b", 150, true).is_none());
        assert!(url("c", 150, true).is_none() && url("c", 150, false).is_some());
        assert_eq!(url("missing", 10, true), None);
    }
}
