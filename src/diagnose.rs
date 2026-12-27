//! The report of `--diagnose`: enough to see what is wrong, and nothing private.
//! Counts and rule names only; no title, address or link.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use jiff::ZonedDateTime;
use serde_json::{Map, Value};

use crate::config::Config;
use crate::event::{apply_filters, window};
use crate::fetch::{self, Options};
use crate::lang::message;
use crate::login::{self, LoginError};
use crate::text::{human_delta, short};
use crate::{google, msg};

const MAX_EVENTS: usize = 5;

pub fn report(options: &Options, config: &Config, cache: &Value, now: i64) -> String {
    let backend = options.backend.as_deref().unwrap_or(config.word("backend"));
    let service = std::env::var("OMEETINGBAR_SERVICE").unwrap_or_else(|_| "-".into());
    let missing = if options.config.exists() { String::new() } else { msg!("diagMissingSuffix") };
    let via_flag = if options.backend.is_some() { msg!("diagViaFlag") } else { String::new() };
    let mut lines = vec![
        msg!("diagTitle"),
        String::new(),
        msg!("diagEnv"),
        msg!(
            "diagTime",
            ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S"),
            ZonedDateTime::now().strftime("%:z")
        ),
        msg!("diagVersion", fetch::installed_version(), service),
        String::new(),
        msg!("diagConfig"),
        msg!("diagFile", options.config.display(), missing),
    ];
    if !config.warning.is_empty() {
        lines.push(msg!("diagProblem", config.warning));
    }
    lines.extend([
        msg!("diagBackend", backend, via_flag),
        msg!("diagWindow", config.int("lookahead_minutes"), config.int("grace_seconds")),
        msg!("diagLead", config.int("alert_lead_seconds")),
        msg!("diagRefresh", config.int("refresh_seconds")),
        msg!("diagIcsSources", config.list("ics_urls").len()),
        String::new(),
        msg!("diagCalendars"),
    ]);
    if backend == "google" || (backend == "ics" && config.flag("include_google_calendar")) {
        lines.extend(calendars(config, now));
    } else {
        lines.push(msg!("diagNoGoogle"));
    }
    lines.extend([String::new(), msg!("diagCache")]);
    lines.extend(cache_summary(&options.out, cache, now));
    lines.extend([String::new(), msg!("diagJoin")]);
    lines.extend(join_rules(options, config, backend, cache, now));
    lines.join("\n") + "\n"
}

fn calendars(config: &Config, now: i64) -> Vec<String> {
    let login = if login::has_own() { login::LOGIN_COMMAND } else { "GNOME Online Accounts" };
    let mut lines = vec![msg!("diagLogin", login)];
    match google::fetch(&config.excluded(), (now, now + 60)) {
        Ok(fetched) => {
            let failed = fetched.failed.len();
            lines.push(msg!("calEnabled", fetched.calendars.len() + failed + fetched.excluded));
            lines.push(msg!("calExcluded", fetched.excluded));
            let details =
                fetched.failed.into_iter().map(|(_, _, detail)| detail).chain(fetched.lost_accounts);
            lines.extend(details.map(|detail| msg!("calQueryFailed", detail)));
        }
        Err(LoginError::NoAccount) => {
            lines.push(msg!(
                "calQueryFailed",
                msg!("noGoogleAccount", login::LOGIN_COMMAND, login::GOA_DIALOG)
            ));
        }
        Err(LoginError::SignIn) => lines.push(msg!("calQueryFailed", msg!("syncSignIn", login::place()))),
        Err(LoginError::Failed(detail)) => lines.push(msg!("calQueryFailed", detail)),
    }
    lines
}

fn join_rules(options: &Options, config: &Config, backend: &str, cache: &Value, now: i64) -> Vec<String> {
    let window = window(config, now);
    let reading = match fetch::read(config, backend, options, now, window, cache, false) {
        Ok(reading) => reading,
        Err(error) => return vec![msg!("joinBackendError", error.message)],
    };
    let mut events = apply_filters(reading.events, config, window.1);
    events.retain(|event| event.end > now);
    let notes = reading.warnings.into_iter().chain([reading.failure]).filter(|note| !note.is_empty());
    let mut lines: Vec<String> = notes.map(|note| msg!("joinNote", note)).collect();
    for (index, event) in events.iter().take(MAX_EVENTS).enumerate() {
        let no_url = if event.url.is_empty() { msg!("joinNoUrl") } else { String::new() };
        lines.push(msg!("joinEvent", index + 1, event.join_rule, no_url));
    }
    lines.push(match events.len() {
        0 => msg!("joinNone"),
        1 => msg!("joinCountOne", 1),
        count => msg!("joinCount", count, count.min(MAX_EVENTS)),
    });
    lines
}

/// What `--diagnose` shows of a cache.
fn cache_summary(path: &Path, cache: &Value, now: i64) -> Vec<String> {
    let mut lines = vec![msg!("cacheFile", path.display())];
    let Ok(info) = fs::metadata(path) else {
        lines.push(msg!("cacheAbsent"));
        return lines;
    };
    let mode = |mode: u32| format!("{:04o}", mode & 0o777);
    let directory = path.parent().and_then(|dir| fs::metadata(dir).ok()).map_or(0, |info| info.mode());
    lines.push(msg!("cacheMode", mode(info.mode()), mode(directory)));
    lines.push(msg!("cacheAge", human_delta(now - info.mtime())));
    if cache.as_object().is_none_or(Map::is_empty) {
        lines.push(msg!("cacheContent"));
        return lines;
    }
    let text = |key: &str| cache[key].as_str().unwrap_or("-").to_string();
    let ago = |key: &str| match cache[key].as_i64() {
        Some(stamp) if stamp > 0 => msg!("ago", human_delta(now - stamp)),
        _ => msg!("never"),
    };
    let stale = if cache["stale"] == true { msg!("staleSuffix") } else { String::new() };
    lines.push(msg!("cacheSchema", cache["schema"], text("backend")));
    lines.push(msg!("cacheStatus", text("status"), stale));
    for (key, label) in [("error", "cacheError"), ("warning", "cacheWarning")] {
        if cache[key].as_str().is_some_and(|text| !text.is_empty()) {
            lines.push(message(label, &[&short(&text(key), 200)]));
        }
    }
    lines.push(msg!("cacheCount", cache["events"].as_array().map_or(0, Vec::len)));
    lines.push(msg!("cacheSync", ago("refreshed_at")));
    lines.push(msg!("cacheSyncOk", ago("refresh_ok_at")));
    lines
}
