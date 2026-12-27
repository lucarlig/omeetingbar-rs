//! `omeetingbar.json`, read by the rules Service.qml and Widget.qml follow too,
//! so that the warning on screen and what the alert does cannot disagree.

use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::text::{name_key, short};
use crate::{lang, msg};

enum Rule {
    /// Rounded half up, then clamped to the range.
    Int(i64, i64),
    Bool,
    List,
    Enum(&'static [&'static str]),
    /// A path, or a boolean token.
    Sound,
    /// "#rrggbb".
    Color,
    Object(&'static [(&'static str, Rule)]),
}

const NO_LIMIT: i64 = i64::MAX;

/// The keys this program uses.
const OWN_RULES: &[(&str, Rule)] = &[
    // "eds" is what the Python version called the Google backend.
    ("backend", Rule::Enum(&["google", "ics", "demo", "eds"])),
    ("ics_urls", Rule::List),
    ("include_google_calendar", Rule::Bool),
    ("lookahead_minutes", Rule::Int(0, 30 * 24 * 60)),
    ("refresh_seconds", Rule::Int(0, NO_LIMIT)),
    ("fetch_interval_seconds", Rule::Int(5, 900)),
    ("alert_lead_seconds", Rule::Int(0, 3600)),
    ("grace_seconds", Rule::Int(0, 3600)),
    ("skip_all_day", Rule::Bool),
    ("skip_declined", Rule::Bool),
    ("min_duration_minutes", Rule::Int(0, NO_LIMIT)),
    ("title_blocklist", Rule::List),
    ("calendars_exclude", Rule::List),
    ("language", Rule::Enum(&["auto", "de", "en"])),
];

/// Keys only the QML reads. Checked here all the same: the QML has no way to
/// tell the user about a typo.
const VIEW_RULES: &[(&str, Rule)] = &[
    ("auto_dismiss_seconds", Rule::Int(0, 600)),
    ("inhibit_lead_seconds", Rule::Int(0, 7200)),
    ("notify", Rule::Bool),
    ("notify_details", Rule::Bool),
    ("wake_display", Rule::Bool),
    ("sound", Rule::Sound),
    ("colors", Rule::Object(&[("running", Rule::Color), ("upcoming", Rule::Color)])),
    (
        "widget",
        Rule::Object(&[
            ("warn_minutes", Rule::Int(0, 1440)),
            ("max_title_chars", Rule::Int(4, 200)),
            ("hide_when_empty", Rule::Bool),
        ]),
    ),
];

fn rule_for<'a>(rules: &'a [(&str, Rule)], key: &str) -> Option<&'a Rule> {
    rules.iter().find(|(name, _)| *name == key).map(|(_, rule)| rule)
}

fn is_own(key: &str) -> bool {
    rule_for(OWN_RULES, key).is_some()
}

/// Keys written into the cache for a later run to fall back on. Not the feed
/// URLs, which are secrets, and not the language, which the service passes in.
fn is_kept(key: &str) -> bool {
    is_own(key) && key != "ics_urls" && key != "language"
}

#[derive(Debug, PartialEq)]
enum Note {
    Clean,
    Clamped,
    Items,
}

fn bool_token(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(number) => match number.as_f64()? {
            1.0 => Some(true),
            0.0 => Some(false),
            _ => None,
        },
        Value::String(text) => match js_trim(text).to_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// JavaScript's `String.trim()`.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

fn is_decimal(text: &str) -> bool {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let text = text.strip_prefix('-').unwrap_or(text);
    match text.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(text),
    }
}

fn is_color(text: &str) -> bool {
    text.strip_prefix('#').is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The value under its rule, or None when the rule rejects it.
fn parse(rule: &Rule, value: &Value) -> Option<(Value, Note)> {
    match rule {
        Rule::Int(low, high) => {
            let number = match value {
                Value::Number(number) => number.as_f64()?,
                Value::String(text) => {
                    let text = js_trim(text);
                    is_decimal(text).then(|| text.parse::<f64>().ok())??
                }
                _ => return None,
            };
            if !number.is_finite() {
                return None;
            }
            // Math.round: a half goes up, below zero as well.
            let floor = number.floor();
            #[expect(clippy::cast_possible_truncation, reason = "it ends at the limits, as wanted")]
            let whole = if number - floor >= 0.5 { floor + 1.0 } else { floor } as i64;
            let kept = whole.clamp(*low, *high);
            Some((json!(kept), if kept == whole { Note::Clean } else { Note::Clamped }))
        }
        Rule::Bool => bool_token(value).map(|flag| (json!(flag), Note::Clean)),
        Rule::List => match value {
            Value::String(_) => Some((json!([value]), Note::Clean)),
            Value::Array(items) => {
                let kept: Vec<&Value> = items.iter().filter(|item| item.is_string()).collect();
                if kept.is_empty() && !items.is_empty() {
                    return None;
                }
                let note = if kept.len() == items.len() { Note::Clean } else { Note::Items };
                Some((json!(kept), note))
            }
            _ => None,
        },
        Rule::Enum(words) => {
            let word = js_trim(value.as_str()?).to_lowercase();
            let word = words.iter().find(|known| **known == word)?;
            Some((json!(if *word == "eds" { "google" } else { word }), Note::Clean))
        }
        Rule::Sound => {
            (value.is_string() || bool_token(value).is_some()).then(|| (value.clone(), Note::Clean))
        }
        Rule::Color => is_color(js_trim(value.as_str()?)).then(|| (value.clone(), Note::Clean)),
        Rule::Object(_) => None,
    }
}

/// The settings a run works with.
pub struct Config {
    values: Map<String, Value>,
    /// What this run writes into the cache for the next one to fall back on.
    pub settings: Map<String, Value>,
    /// Every problem found in the file, for the user.
    pub warning: String,
    /// The file could not be used as written.
    pub broken: bool,
}

impl Config {
    fn defaults() -> Self {
        let values = json!({
            "backend": "google",
            "ics_urls": [],
            "include_google_calendar": false,
            // The bar promises to name the next meeting, and on a Friday
            // evening that is Monday morning.
            "lookahead_minutes": 10080,
            "refresh_seconds": 300,
            "fetch_interval_seconds": 60,
            "alert_lead_seconds": 60,
            "grace_seconds": 300,
            "skip_all_day": true,
            "skip_declined": true,
            "min_duration_minutes": 0,
            "title_blocklist": [],
            "calendars_exclude": [],
            "language": "auto",
        });
        let Value::Object(values) = values else { unreachable!("a literal object") };
        Config { values, settings: Map::new(), warning: String::new(), broken: false }
    }

    /// How long a source is left alone after it answered.
    pub fn refresh_pause(&self) -> i64 {
        self.int("refresh_seconds").max(self.int("fetch_interval_seconds"))
    }

    pub fn int(&self, key: &str) -> i64 {
        self.values[key].as_i64().unwrap_or_default()
    }

    pub fn flag(&self, key: &str) -> bool {
        self.values[key].as_bool().unwrap_or_default()
    }

    pub fn word(&self, key: &str) -> &str {
        self.values[key].as_str().unwrap_or_default()
    }

    pub fn list(&self, key: &str) -> Vec<&str> {
        self.values[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect()
    }

    /// `calendars_exclude` in the form calendar names and ids are compared in.
    pub fn excluded(&self) -> BTreeSet<String> {
        let names = self.list("calendars_exclude").into_iter().map(name_key);
        names.filter(|name| !name.is_empty()).collect()
    }

    #[cfg(test)]
    pub fn all(&self) -> Value {
        Value::Object(self.values.clone())
    }

    fn keep(&mut self, previous: &Map<String, Value>, key: &str) {
        self.values.insert(key.to_string(), previous[key].clone());
        self.settings.insert(key.to_string(), previous[key].clone());
    }

    /// Never fails: a missing file means the defaults, and one that cannot be
    /// used falls back to the settings of the last run, found in `cache`.
    pub fn load(path: &Path, cache: &Value) -> Self {
        let previous = settings_of(cache);
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into());
        let mut config = Config::defaults();
        let mut detail = None;
        let raw = match fs::read(path) {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                serde_json::from_str::<Value>(js_trim(&text))
                    .inspect_err(|error| {
                        detail = Some(msg!("cfgWhere", error.line(), error.column().max(1)));
                    })
                    .unwrap_or_default()
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                lang::choose("");
                return config;
            }
            Err(error) => {
                detail = Some(error.kind().to_string());
                Value::Null
            }
        };
        let Value::Object(raw) = raw else {
            lang::choose("");
            let kept: Vec<&String> = previous.keys().collect();
            config.warning = match (&detail, kept.is_empty()) {
                (Some(detail), true) => msg!("cfgUnreadable", name, detail),
                (Some(detail), false) => msg!("cfgUnreadableKept", name, detail),
                (None, true) => msg!("cfgNotObject", name),
                (None, false) => msg!("cfgNotObjectKept", name),
            };
            for key in kept {
                config.keep(&previous, key);
            }
            config.broken = true;
            return config;
        };
        config.apply(&raw, &previous, &name);
        config
    }

    fn apply(&mut self, raw: &Map<String, Value>, previous: &Map<String, Value>, name: &str) {
        // The language first: the warnings below are written in it.
        if let Some((language, _)) =
            raw.get("language").and_then(|value| parse(&OWN_RULES[OWN_RULES.len() - 1].1, value))
        {
            self.values.insert("language".into(), language);
        }
        lang::choose(self.word("language"));

        let mut found = Problems::default();
        for (key, value) in raw {
            let rule = rule_for(OWN_RULES, key).or_else(|| rule_for(VIEW_RULES, key));
            match (rule, value) {
                (None, _) => found.unknown(key),
                (Some(_), Value::Null) => {}
                (Some(Rule::Object(rules)), Value::Object(inner)) => {
                    for (inner_key, value) in inner {
                        let full = format!("{key}.{inner_key}");
                        match rule_for(rules, inner_key) {
                            None => found.unknown(&full),
                            Some(_) if value.is_null() => {}
                            Some(rule) => {
                                found.check(&full, rule, value);
                            }
                        }
                    }
                }
                (Some(rule), value) => {
                    if let Some(parsed) = found.check(key, rule, value).filter(|_| is_own(key)) {
                        if is_kept(key) {
                            self.settings.insert(key.clone(), parsed.clone());
                        }
                        self.values.insert(key.clone(), parsed);
                    }
                }
            }
        }
        let (fallback, defaulted): (Vec<&String>, Vec<&String>) =
            found.rejected.iter().partition(|key| previous.contains_key(*key));
        for key in &fallback {
            self.keep(previous, key);
        }
        self.broken = found.rejected.iter().any(|key| is_own(key));

        let list = |keys: &[&String]| keys.iter().map(|key| key.as_str()).collect::<Vec<_>>().join(", ");
        let mut warnings = Vec::new();
        if !defaulted.is_empty() {
            warnings.push(msg!("cfgInvalid", name, list(&defaulted)));
        }
        if !fallback.is_empty() {
            warnings.push(msg!("cfgInvalidKept", name, list(&fallback)));
        }
        if !found.clamped.is_empty() {
            warnings.push(msg!("cfgClamped", name, found.clamped.join(", ")));
        }
        if !found.items.is_empty() {
            warnings.push(msg!("cfgListItems", name, list(&found.items.iter().collect::<Vec<_>>())));
        }
        if !found.unknown.is_empty() {
            let shown: Vec<&String> = found.unknown.iter().take(5).collect();
            let more = if found.unknown.len() > 5 { ", …" } else { "" };
            warnings.push(msg!("cfgUnknown", name, list(&shown) + more));
        }
        self.warning = warnings.join(" ");
    }
}

#[derive(Default)]
struct Problems {
    rejected: BTreeSet<String>,
    clamped: Vec<String>,
    items: BTreeSet<String>,
    unknown: BTreeSet<String>,
}

impl Problems {
    fn unknown(&mut self, key: &str) {
        self.unknown.insert(short(key, 40));
    }

    fn check(&mut self, key: &str, rule: &Rule, value: &Value) -> Option<Value> {
        let Some((parsed, note)) = parse(rule, value) else {
            self.rejected.insert(key.to_string());
            return None;
        };
        match note {
            Note::Clean => {}
            Note::Clamped => {
                self.clamped.push(format!("{key} {} → {parsed}", short(&value.to_string(), 24)));
            }
            Note::Items => {
                self.items.insert(key.to_string());
            }
        }
        Some(parsed)
    }
}

/// The settings an earlier run wrote into its cache, checked again: the cache
/// is a file the user can edit.
pub fn settings_of(cache: &Value) -> Map<String, Value> {
    let stored = cache["settings"].as_object().into_iter().flatten();
    stored
        .filter(|(key, _)| is_kept(key))
        .filter_map(|(key, value)| Some((key.clone(), parse(rule_for(OWN_RULES, key)?, value)?.0)))
        .collect()
}

pub fn home() -> PathBuf {
    PathBuf::from(env::var_os("HOME").unwrap_or_else(|| "/nonexistent".into()))
}

pub fn default_path() -> PathBuf {
    home().join(".config/omarchy/omeetingbar.json")
}
