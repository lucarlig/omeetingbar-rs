//! One run: read the calendars, write the cache, end. The cache says when the
//! next run is due; the service starts it then, or earlier when something
//! happens, such as the network coming back.

use std::env;
use std::os::unix::process::parent_id;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

use jiff::ToSpan;
use serde_json::{Value, json};

use crate::config::{self, Config};
use crate::event::{self, Event, MAX_EVENTS, Reading, SourceError, previous_events};
use crate::text::short;
use crate::{cache, demo, diagnose, feeds, google, inject, msg};

/// 2: the cache is the whole agenda, with finished and declined meetings in it.
const SCHEMA_VERSION: i64 = 2;

/// The bar calls a cache outdated that is much older than this.
const LONGEST_PAUSE: i64 = 900;
const SHORTEST_PAUSE: i64 = 5;

const HELP: &str = "\
Usage: omeetingbar fetch [options]

Writes the meeting cache that the OMeetingBar plugin shows.

  --config PATH      config file (~/.config/omarchy/omeetingbar.json)
  --out PATH         cache file ($XDG_RUNTIME_DIR/omeetingbar/events.json)
  --backend NAME     google, ics or demo, whatever the config says
  --refresh          ask the network now, whatever refresh_seconds says
  --in-seconds N     arm a test meeting that starts in N seconds
  --print            print the JSON, write no file
  --diagnose         print a readiness report, write no file
  -h, --help         this text";

#[derive(Default)]
pub struct Options {
    pub config: PathBuf,
    pub out: PathBuf,
    pub backend: Option<String>,
    pub in_seconds: Option<i64>,
    pub refresh: bool,
    diagnose: bool,
    print: bool,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut options = Options {
            config: config::default_path(),
            out: cache::runtime_dir().join("events.json"),
            ..Options::default()
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) =
                arg.split_once('=').map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
            let mut value = || {
                let next = inline.map(str::to_string).or_else(|| args.next().cloned());
                next.ok_or_else(|| msg!("missingArgument", name))
            };
            match name {
                "--config" => options.config = value()?.into(),
                "--out" => options.out = value()?.into(),
                "--backend" => {
                    let backend = value()?;
                    let backend = if backend == "eds" { "google".into() } else { backend };
                    if !["google", "ics", "demo"].contains(&backend.as_str()) {
                        return Err(format!("--backend: {backend}?"));
                    }
                    options.backend = Some(backend);
                }
                "--in-seconds" => {
                    options.in_seconds = Some(value()?.parse().map_err(|_| "--in-seconds: not a number")?);
                }
                "--refresh" => options.refresh = true,
                "--diagnose" => options.diagnose = true,
                "--print" => options.print = true,
                _ => return Err(format!("unknown option {arg}\n\n{HELP}")),
            }
        }
        Ok(options)
    }
}

pub fn read(
    config: &Config,
    backend: &str,
    options: &Options,
    now: i64,
    window: (i64, i64),
    cache: &Value,
    keep: bool,
) -> Result<Reading, SourceError> {
    let state = options.out.with_file_name(google::STATE_FILE);
    let google = || google::read(config, window, now, &state, options.refresh, keep);
    let copies = options.out.with_file_name(feeds::COPY_FILE);
    let feeds = || feeds::read(config, window, now, cache, &copies, options.refresh, keep);
    match backend {
        "demo" => Ok(Reading {
            events: demo::events(now),
            refreshed_at: now,
            refresh_ok_at: now,
            due: Some(now + config.refresh_pause()),
            ..Reading::default()
        }),
        "ics" if config.flag("include_google_calendar") => {
            // Side by side: one after the other they could outlast the service's
            // patience.
            let (feeds, google) = thread::scope(|scope| {
                let google = scope.spawn(google);
                (feeds(), google.join().unwrap_or_else(|_| Err(internal())))
            });
            Ok(combine(feeds, google, cache, window.0))
        }
        "ics" => feeds(),
        _ => google(),
    }
}

fn internal() -> SourceError {
    SourceError { message: msg!("googleUnreachable", "internal error"), keep_stale: true }
}

/// Feeds and Google in one list. A source that failed keeps its last known
/// meetings. The feeds go first, so theirs is the copy that stays of a meeting
/// that is in both.
fn combine(
    feeds: Result<Reading, SourceError>,
    google: Result<Reading, SourceError>,
    cache: &Value,
    window_start: i64,
) -> Reading {
    let mut previous = previous_events(cache);
    previous.retain(|event| event.end >= window_start && !event.calendar_uid.is_empty());
    let (old_feeds, old_google): (Vec<Event>, Vec<Event>) =
        previous.into_iter().partition(Event::is_from_feed);
    let or_old = |result: Result<Reading, SourceError>, old: Vec<Event>| {
        result.unwrap_or_else(|error| Reading {
            events: if error.keep_stale { old } else { Vec::new() },
            failure: error.message,
            retry: true,
            ..Reading::default()
        })
    };
    let (mut all, google) = (or_old(feeds, old_feeds), or_old(google, old_google));
    all.events.extend(google.events);
    all.warnings.extend(google.warnings);
    if !google.failure.is_empty() {
        let gap = if all.failure.is_empty() { "" } else { "; " };
        all.failure = format!("{}{gap}{}", all.failure, google.failure);
    }
    all.due = all.due.into_iter().chain(google.due).min();
    all.retry |= google.retry;
    all.refreshed_at = google.refreshed_at;
    all.refresh_ok_at = google.refresh_ok_at;
    all
}

pub fn installed_version() -> String {
    // bin/omeetingbar lies one folder below the manifest.
    let manifest =
        env::current_exe().ok().and_then(|exe| Some(exe.parent()?.parent()?.join("manifest.json")));
    let manifest = manifest.map_or(Value::Null, |path| cache::load(&path));
    manifest["version"].as_str().unwrap_or_default().trim().to_string()
}

/// True when the service that started this run is older than the plugin on disk.
/// A run from a terminal has no service behind it.
fn restart_needed() -> bool {
    let installed = installed_version();
    let running = env::var("OMEETINGBAR_SERVICE").ok();
    !installed.is_empty() && running.is_some_and(|running| running.trim() != installed)
}

pub fn run(args: &[String], now: i64) -> ExitCode {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    let options = match Options::parse(args) {
        Ok(options) => options,
        Err(problem) => {
            eprintln!("omeetingbar fetch: {problem}");
            return ExitCode::from(2);
        }
    };
    // The cache first: its settings stand in for a config that cannot be read.
    let cache = cache::load(&options.out);
    let config = Config::load(&options.config, &cache);
    if options.diagnose {
        print!("{}", diagnose::report(&options, &config, &cache, now));
        return ExitCode::SUCCESS;
    }
    match write_run(&options, &config, &cache, now) {
        Ok(error) if error.is_empty() => ExitCode::SUCCESS,
        Ok(problem) | Err(problem) => {
            eprintln!("omeetingbar fetch: {problem}");
            ExitCode::FAILURE
        }
    }
}

/// The cache's `error`, or why nothing could be written.
fn write_run(options: &Options, config: &Config, cache: &Value, now: i64) -> Result<String, String> {
    let problem = |path: &Path, error: std::io::Error| {
        format!("cannot write {}: {}", path.display(), short(&error.to_string(), 100))
    };
    let marker = inject::path_beside(&options.out);
    if let Some(seconds) = options.in_seconds {
        inject::arm(&marker, now, seconds).map_err(|error| problem(&marker, error))?;
    }
    let restart = if restart_needed() { msg!("restartNeeded") } else { String::new() };
    let payload = agenda(options, config, cache, now, &marker, &restart);
    if options.print {
        println!("{payload:#}");
    } else {
        cache::write(&options.out, &payload).map_err(|error| problem(&options.out, error))?;
    }
    Ok(payload["error"].as_str().unwrap_or_default().to_string())
}

/// When the service is to start the next run. After a failure that is soon, then
/// less and less often.
fn next_check(config: &Config, now: i64, due: Option<i64>, failures: i64) -> i64 {
    // The agenda shows other days from midnight on.
    let midnight = event::midnight(event::local_time(now).date().saturating_add(1.day()));
    let retry = (failures > 0)
        .then(|| now + (config.int("fetch_interval_seconds") << (failures - 1).min(4)).min(LONGEST_PAUSE));
    let next = due.into_iter().chain(retry).fold(midnight.min(now + LONGEST_PAUSE), i64::min);
    next.max(now + SHORTEST_PAUSE)
}

fn agenda(
    options: &Options,
    config: &Config,
    cache: &Value,
    now: i64,
    marker: &Path,
    restart: &str,
) -> Value {
    let backend = options.backend.as_deref().unwrap_or(config.word("backend"));
    let window = event::window(config, now);
    let grace = config.int("grace_seconds");
    let stamp = |key: &str| cache[key].as_i64().unwrap_or(0).min(now);

    // The restart notice goes first: the bar's tooltip cuts a long warning, and
    // this one a single command clears.
    let mut warnings = vec![restart.to_string(), config.warning.clone()];
    let mut error = String::new();
    let mut stale = false;
    let reading = match read(config, backend, options, now, window, cache, !options.print) {
        Ok(mut reading) => {
            reading.events = event::apply_filters(reading.events, config, window.1);
            warnings.append(&mut reading.warnings);
            if !reading.failure.is_empty() {
                // With meetings left it is a warning. Without any, "no meetings
                // today" would be a lie.
                if reading.events.is_empty() {
                    error.clone_from(&reading.failure);
                } else {
                    warnings.push(reading.failure.clone());
                }
            }
            reading
        }
        Err(failure) => {
            error = failure.message;
            // A broken config may be all that made a state look chosen.
            let events = if failure.keep_stale || config.broken {
                event::stale_events(cache, config, window)
            } else {
                Vec::new()
            };
            stale = !events.is_empty();
            Reading {
                events,
                refreshed_at: stamp("refreshed_at"),
                refresh_ok_at: stamp("refresh_ok_at"),
                retry: true,
                ..Reading::default()
            }
        }
    };

    // Read only now: a test meeting armed during a slow run must not be lost.
    let mut events = reading.events;
    match inject::load(marker, now, grace) {
        Some(armed) => warnings.extend(inject::merge(&mut events, armed, window.1)),
        None if options.in_seconds.is_some() => warnings.push(msg!("injectExpired")),
        None => {}
    }
    let (events, capped) = event::cap(events, now, grace, MAX_EVENTS);
    if capped {
        warnings.push(msg!("maxEvents", MAX_EVENTS));
    }
    warnings.retain(|warning| !warning.is_empty());

    let failures = if reading.retry { stamp("failures") + 1 } else { 0 };

    let mut payload = json!({
        "schema": SCHEMA_VERSION,
        "backend": backend,
        "status": if error.is_empty() { "ok" } else { "error" },
        "error": error,
        "warning": warnings.join(" "),
        "generated_at": now,
        "refreshed_at": reading.refreshed_at,
        "refresh_ok_at": reading.refresh_ok_at,
        "next_check_at": next_check(config, now, reading.due, failures),
        "failures": failures,
        "events": events,
    });
    if stale {
        payload["stale"] = json!(true);
    }
    if !restart.is_empty() {
        // The service cuts the notice out again once the shell has a new process.
        payload["restart_notice"] = json!(restart);
        payload["restart_shell_pid"] = json!(parent_id());
    }
    if !config.settings.is_empty() {
        payload["settings"] = Value::Object(config.settings.clone());
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_check_waits_for_what_is_due() {
        let config = Config::load(Path::new("/nonexistent"), &json!({}));
        let noon = event::midnight("2026-03-02".parse().unwrap()) + 43_200;
        let after = |now: i64, due: Option<i64>, failures| {
            next_check(&config, now, due.map(|due| now + due), failures) - now
        };
        assert_eq!(after(noon, Some(300), 0), 300);
        assert_eq!(after(noon, Some(-20), 0), SHORTEST_PAUSE, "overdue");
        assert_eq!(after(noon, Some(86_400), 0), LONGEST_PAUSE);
        assert_eq!(after(noon + 43_200 - 40, Some(300), 0), 40, "midnight");
        let retries: Vec<i64> = [1, 2, 3, 4, 5, 60].map(|failures| after(noon, None, failures)).into();
        assert_eq!(retries, [60, 120, 240, 480, 900, 900]);
        assert_eq!(after(noon, Some(200), 9), 200, "one source failed, the other is due");
    }
}
