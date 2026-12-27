//! Text rules shared by every source: cleaning, truncation, join links.

/// What Python's `str.split()` and `\s` treat as white space.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Bidi embedding, override and isolate controls. An unterminated one in a
/// title reverses everything drawn after it, the bar's countdown included.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub fn strip_bidi(text: &str) -> String {
    text.chars().filter(|&c| !is_bidi_control(c)).collect()
}

/// Without bidi controls, and with every run of white space as one space.
pub fn collapse(text: &str) -> String {
    let clean = strip_bidi(text);
    let words: Vec<&str> = clean.split(is_space).filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

pub fn short(text: &str, limit: usize) -> String {
    let text = collapse(text);
    if text.chars().count() <= limit {
        return text;
    }
    text.chars().take(limit - 1).chain(['…']).collect()
}

/// How a calendar name meets `calendars_exclude`, on both sides.
pub fn name_key(text: &str) -> String {
    collapse(text).to_lowercase()
}

pub fn human_delta(seconds: i64) -> String {
    let sign = if seconds < 0 { "-" } else { "" };
    let s = seconds.abs();
    match s {
        0..60 => format!("{sign}{s} s"),
        60..3600 => format!("{sign}{} min {} s", s / 60, s % 60),
        3600..86400 => format!("{sign}{} h {} min", s / 3600, s % 3600 / 60),
        _ => format!("{sign}{} d {} h", s / 86400, s % 86400 / 3600),
    }
}

// --- join links -------------------------------------------------------------

const MAX_URL_CHARS: usize = 2048;

/// Hosts, not free-form links: a stray link in a description must not be taken
/// for a room. Providers.js maps the same hosts to a glyph; keep them in step.
const HOSTS: [&str; 12] = [
    "meet.google.com",
    "zoom.us",
    "zoomgov.com",
    "teams.microsoft.com",
    "teams.live.com",
    "webex.com",
    "meet.jit.si",
    "8x8.vc",
    "whereby.com",
    "gotomeeting.com",
    "meet.goto.com",
    "gotomeet.me",
];

/// Slack and Discord also carry plain links to messages and servers, so there
/// only a huddle, a voice channel or an invite counts.
const ROOM_PREFIXES: [&str; 4] =
    ["app.slack.com/huddle/", "discord.com/channels/", "discordapp.com/channels/", "discord.gg/"];

const SCHEME: &str = "https://";

fn is_zero_width(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200d}' | '\u{feff}')
}

/// Whether a link in running text goes on with `c`. It also ends at Markdown
/// emphasis, at a backslash (browsers read it as "/") and at the zero-width
/// characters that text pasted from chat tools carries.
fn in_url(c: char) -> bool {
    !is_space(c) && !is_zero_width(c) && !"<>\"'*|\\".contains(c)
}

fn is_host_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '.'
}

/// A character that would continue the host name. The non-ASCII ones look like
/// the letters i, s and k, and a browser opens another host for them.
fn continues_host(c: char) -> bool {
    is_host_char(c) || matches!(c, 'ı' | 'İ' | 'ſ' | '\u{212a}')
}

fn url_run(text: &str) -> usize {
    text.find(|c| !in_url(c)).unwrap_or(text.len())
}

fn listed_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    HOSTS.iter().any(|known| {
        host.strip_suffix(known).is_some_and(|labels| {
            labels.is_empty()
                || labels
                    .strip_suffix('.')
                    .is_some_and(|labels| labels.split('.').all(|label| !label.is_empty()))
        })
    })
}

/// The length of a provider link at the start of `text`, if there is one.
fn provider_match(text: &str) -> Option<usize> {
    let rest = text.strip_prefix(SCHEME)?;
    let host_len = rest.find(|c| !is_host_char(c)).unwrap_or(rest.len());
    let after = &rest[host_len..];
    if listed_host(&rest[..host_len]) && !after.starts_with(continues_host) {
        let digits = after
            .strip_prefix(':')
            .map_or(0, |port| port.find(|c: char| !c.is_ascii_digit()).unwrap_or(port.len()));
        let port = if (1..=5).contains(&digits) && !after[1 + digits..].starts_with(continues_host) {
            1 + digits
        } else {
            0
        };
        let path = &after[port..];
        let path_len = if path.starts_with(['/', '?', '#']) { url_run(path) } else { 0 };
        return Some(SCHEME.len() + host_len + port + path_len);
    }
    ROOM_PREFIXES.iter().find_map(|prefix| {
        let head = rest.get(..prefix.len())?;
        let room = url_run(&rest[prefix.len()..]);
        (head.eq_ignore_ascii_case(prefix) && room > 0).then_some(SCHEME.len() + prefix.len() + room)
    })
}

/// https only, no white space, no backslash, bounded, and without the sentence
/// punctuation that prose leaves behind a link.
pub fn clean_url(value: &str) -> &str {
    let value = value
        .trim_matches(is_space)
        .trim_end_matches(|c| ".,;:!?)]}>\"'*_~|".contains(c) || is_zero_width(c));
    let usable = value.len() > SCHEME.len()
        && value.starts_with(SCHEME)
        && value.chars().count() <= MAX_URL_CHARS
        && !value.contains(|c| is_space(c) || c == '\\');
    if usable { value } else { "" }
}

/// `value` when the whole of it is a provider link, else "".
pub fn provider_url(value: &str) -> &str {
    let url = clean_url(value);
    if provider_match(url) == Some(url.len()) { url } else { "" }
}

fn unescape_html(text: &str) -> String {
    // &amp; last, so "&amp;lt;" ends as the literal "&lt;". Entities without a
    // semicolon stay: "?pwd=x&region=eu" is no "®ion".
    [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&nbsp;", " "),
        ("&amp;", "&"),
    ]
    .iter()
    .fold(text.to_string(), |text, (entity, plain)| text.replace(entity, plain))
}

/// The first provider link in running text.
fn find_url(text: &str) -> Option<String> {
    let text = unescape_html(text);
    let mut at = 0;
    while let Some(found) = text[at..].find(SCHEME) {
        at += found;
        match provider_match(&text[at..]) {
            Some(length) => {
                let url = provider_url(&text[at..at + length]);
                if !url.is_empty() {
                    return Some(url.to_string());
                }
                at += length;
            }
            None => at += SCHEME.len(),
        }
    }
    None
}

/// The join link and the rule that found it. The calendar's own conference
/// fields go first, then the location, then the description.
pub fn pick_join_url(
    conference: &str,
    google_conference: &str,
    location: &str,
    description: &str,
) -> (String, &'static str) {
    for (value, rule) in [(conference, "conference"), (google_conference, "x-google-conference")] {
        let url = provider_url(value);
        if !url.is_empty() {
            return (url.to_string(), rule);
        }
    }
    for (text, rule) in [(location, "location-regex"), (description, "description-regex")] {
        if let Some(url) = find_url(text) {
            return (url, rule);
        }
    }
    (String::new(), "none")
}
