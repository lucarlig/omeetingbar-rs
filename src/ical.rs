//! Reads iCalendar text and expands its series into the meetings of a window.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;

use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};
use rrule::{RRule, RRuleSet, Unvalidated};

use crate::event::{MAX_EVENTS, local_epoch, wall_to_utc};
use crate::windows_zones::WINDOWS_ZONES;

// --- content lines ----------------------------------------------------------

/// Joins the lines that iCalendar folds at 75 bytes.
pub fn unfold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.trim_start_matches('\u{feff}').split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(rest) = line.strip_prefix([' ', '\t']) {
            out += rest;
        } else if !line.is_empty() {
            out.push('\n');
            out += line;
        }
    }
    out
}

struct Property<'a> {
    name: &'a str,
    params: &'a str,
    value: &'a str,
}

impl<'a> Property<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let mut quoted = false;
        let colon = line.find(|c| {
            quoted ^= c == '"';
            c == ':' && !quoted
        })?;
        let (head, value) = (&line[..colon], &line[colon + 1..]);
        let (name, params) = head.split_once(';').unwrap_or((head, ""));
        Some(Property { name, params, value })
    }

    fn param(&self, name: &str) -> Option<&'a str> {
        self.params.split(';').find_map(|param| {
            let (key, value) = param.split_once('=')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim_matches('"'))
        })
    }
}

#[derive(Default)]
pub struct Component<'a> {
    name: &'a str,
    properties: Vec<Property<'a>>,
    children: Vec<Component<'a>>,
}

impl<'a> Component<'a> {
    /// Every component of an unfolded text, under one nameless root. Lines that
    /// are no property, and an END without its BEGIN, are passed over.
    pub fn parse(text: &'a str) -> Self {
        let mut open = vec![Component::default()];
        for property in text.split('\n').filter_map(Property::parse) {
            if property.name.eq_ignore_ascii_case("BEGIN") {
                open.push(Component { name: property.value.trim(), ..Default::default() });
            } else if property.name.eq_ignore_ascii_case("END") {
                if open.last().is_some_and(|last| last.is(property.value.trim())) && open.len() > 1 {
                    let done = open.pop().unwrap_or_default();
                    open.last_mut().expect("the root stays").children.push(done);
                }
            } else if let Some(last) = open.last_mut() {
                last.properties.push(property);
            }
        }
        // A feed cut off in the middle keeps what is complete.
        while open.len() > 1 {
            let mut cut = open.pop().unwrap_or_default();
            let parent = open.last_mut().expect("the root stays");
            if cut.is("VCALENDAR") {
                parent.children.push(cut);
            } else {
                parent.children.append(&mut cut.children);
            }
        }
        open.pop().unwrap_or_default()
    }

    fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }

    pub fn children(&self, name: &str) -> impl Iterator<Item = &Component<'a>> {
        self.children.iter().filter(move |child| child.is(name))
    }

    fn all(&self, name: &str) -> impl Iterator<Item = &Property<'a>> {
        self.properties.iter().filter(move |property| property.name.eq_ignore_ascii_case(name))
    }

    fn raw(&self, name: &str) -> &'a str {
        self.all(name).next().map_or("", |property| property.value.trim())
    }

    /// A TEXT value with its escapes undone.
    pub fn text(&self, name: &str) -> String {
        let mut out = String::new();
        let mut chars = self.all(name).next().map_or("", |property| property.value).chars();
        while let Some(c) = chars.next() {
            match (c, chars.clone().next()) {
                ('\\', Some('n' | 'N')) => out.push('\n'),
                ('\\', Some(escaped @ ('\\' | ',' | ';'))) => out.push(escaped),
                _ => {
                    out.push(c);
                    continue;
                }
            }
            chars.next();
        }
        out
    }
}

// --- time zones -------------------------------------------------------------

#[derive(Clone)]
enum Zone {
    Known(chrono_tz::Tz),
    /// A zone that only the feed describes.
    Custom(Rc<Vec<Change>>),
}

/// A clock change: when it happens, on the wall and in UTC, and the offset after.
struct Change {
    wall: NaiveDateTime,
    utc: NaiveDateTime,
    offset: Duration,
}

impl PartialEq for Zone {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Zone::Known(a), Zone::Known(b)) => a == b,
            (Zone::Custom(a), Zone::Custom(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

const UTC: Zone = Zone::Known(chrono_tz::UTC);

impl Zone {
    fn to_utc(&self, wall: NaiveDateTime) -> NaiveDateTime {
        match self {
            Zone::Known(zone) => wall_to_utc(zone, wall),
            Zone::Custom(changes) => wall - offset_at(changes, |change| change.wall <= wall),
        }
    }

    fn to_wall(&self, utc: NaiveDateTime) -> NaiveDateTime {
        match self {
            Zone::Known(zone) => zone.from_utc_datetime(&utc).naive_local(),
            Zone::Custom(changes) => utc + offset_at(changes, |change| change.utc <= utc),
        }
    }

    /// An IANA name, a Windows name, or an IANA name behind a vendor prefix such
    /// as "/freeassociation.sourceforge.net/Europe/Berlin".
    fn known(name: &str) -> Option<Self> {
        let name = name.trim_matches('/');
        if let Ok(zone) = name.parse() {
            return Some(Zone::Known(zone));
        }
        if let Some((_, iana)) = WINDOWS_ZONES.iter().find(|(windows, _)| *windows == name) {
            return iana.parse().ok().map(Zone::Known);
        }
        name.match_indices('/').find_map(|(at, _)| name[at + 1..].parse().ok()).map(Zone::Known)
    }
}

fn offset_at(changes: &[Change], passed: impl Fn(&Change) -> bool) -> Duration {
    let last = changes.iter().rev().find(|change| passed(change));
    last.or(changes.first()).map_or(Duration::zero(), |change| change.offset)
}

/// "+0130" or "-053045".
fn parse_offset(text: &str) -> Option<Duration> {
    let digits = text.get(1..)?;
    let part = |at: usize| digits.get(at..at + 2).unwrap_or("0").parse::<i64>().ok();
    let seconds = part(0)? * 3600 + part(2)? * 60 + part(4)?;
    Some(Duration::seconds(if text.starts_with('-') { -seconds } else { seconds }))
}

struct Zones<'a> {
    named: HashMap<&'a str, Zone>,
}

impl<'a> Zones<'a> {
    fn read(calendars: &Component<'a>, until: NaiveDateTime) -> Self {
        let mut named = HashMap::new();
        for zone in calendars.children("VCALENDAR").flat_map(|calendar| calendar.children("VTIMEZONE")) {
            let name = zone.raw("TZID");
            if let Some(zone) = Zone::known(name).or_else(|| custom_zone(zone, until)) {
                named.entry(name).or_insert(zone);
            }
        }
        Zones { named }
    }

    fn find(&self, name: &str) -> Option<Zone> {
        self.named.get(name).cloned().or_else(|| Zone::known(name))
    }
}

fn custom_zone(zone: &Component, until: NaiveDateTime) -> Option<Zone> {
    let mut changes = Vec::new();
    for observance in &zone.children {
        let offset = parse_offset(observance.raw("TZOFFSETTO"))?;
        let before = parse_offset(observance.raw("TZOFFSETFROM")).unwrap_or(offset);
        let (first, _) = parse_wall(observance.raw("DTSTART"))?;
        let mut walls = vec![first];
        if let Some(rule) = observance.all("RRULE").next().and_then(|rule| Rule::parse(rule.value)) {
            let end = rule.until.map_or(until, |(end, _)| (end + before).min(until));
            walls.extend(rule.expand(first, first, end)?);
        }
        let zoneless = Zones { named: HashMap::new() };
        walls.extend(times(observance, "RDATE", &zoneless)?.into_iter().map(|(time, _)| time.wall));
        changes.extend(walls.into_iter().map(|wall| Change { wall, utc: wall - before, offset }));
    }
    changes.sort_by_key(|change| change.wall);
    (!changes.is_empty()).then(|| Zone::Custom(Rc::new(changes)))
}

// --- dates and times --------------------------------------------------------

#[derive(Clone, PartialEq)]
pub struct Time {
    wall: NaiveDateTime,
    /// None floats: the time on the clock wherever the user is.
    zone: Option<Zone>,
    pub is_date: bool,
}

impl Time {
    fn new(wall: NaiveDateTime, zone: Option<Zone>) -> Self {
        Time { wall, zone, is_date: false }
    }

    /// Floating times count as UTC here, for comparisons only.
    fn utc(&self) -> NaiveDateTime {
        self.zone.as_ref().map_or(self.wall, |zone| zone.to_utc(self.wall))
    }

    pub fn epoch(&self) -> i64 {
        match self.zone {
            Some(_) => self.utc().and_utc().timestamp(),
            None => local_epoch(self.wall),
        }
    }

    /// As a time in `zone`, unless it has one of its own.
    fn within(mut self, zone: Option<&Zone>) -> Self {
        self.is_date = false;
        self.zone = self.zone.or_else(|| zone.cloned());
        self
    }

    fn until(&self, end: &Time) -> Duration {
        if self.zone == end.zone { end.wall - self.wall } else { end.utc() - self.utc() }
    }

    /// The ways a RECURRENCE-ID or EXDATE can name this time.
    fn ids(&self) -> Vec<NaiveDateTime> {
        if self.zone.is_some() { vec![self.utc(), self.wall] } else { vec![self.wall] }
    }
}

/// "20261227", "20261227T093000" or the latter with a Z. The flag says whether
/// it is in UTC; a plain date reads as its midnight.
fn parse_wall(text: &str) -> Option<(NaiveDateTime, bool)> {
    let text = text.trim();
    let (text, utc) = text.strip_suffix('Z').map_or((text, false), |text| (text, true));
    let wall = if text.len() == 8 {
        NaiveDate::parse_from_str(text, "%Y%m%d").ok()?.and_time(NaiveTime::MIN)
    } else {
        NaiveDateTime::parse_from_str(text, "%Y%m%dT%H%M%S").ok()?
    };
    Some((wall, utc))
}

/// "P1DT2H30M", "-PT15M" or "P2W".
fn parse_duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (negative, text) = text.strip_prefix('-').map_or((false, text), |text| (true, text));
    let mut seconds = 0i64;
    let mut number = String::new();
    for c in text.trim_start_matches('+').strip_prefix('P')?.chars() {
        let unit = match c {
            '0'..='9' => {
                number.push(c);
                continue;
            }
            'T' => continue,
            'W' => 604_800,
            'D' => 86_400,
            'H' => 3600,
            'M' => 60,
            'S' => 1,
            _ => return None,
        };
        seconds = seconds.checked_add(number.parse::<i64>().ok()?.checked_mul(unit)?)?;
        number.clear();
    }
    Duration::try_seconds(if negative { -seconds } else { seconds })
}

fn parse_time(text: &str, zone: Option<Zone>) -> Option<Time> {
    let (wall, utc) = parse_wall(text)?;
    let is_date = text.trim().len() == 8;
    Some(Time {
        wall,
        zone: if is_date {
            None
        } else if utc {
            Some(UTC)
        } else {
            zone
        },
        is_date,
    })
}

/// Every time of a property that can hold a list. RDATE can hold periods, whose
/// length comes along.
fn times(component: &Component, name: &str, zones: &Zones) -> Option<Vec<(Time, Option<Duration>)>> {
    let mut found = Vec::new();
    for property in component.all(name) {
        let zone = property.param("TZID").and_then(|name| zones.find(name));
        for value in property.value.split(',').filter(|value| !value.trim().is_empty()) {
            let (start, end) = value.split_once('/').map_or((value, None), |(a, b)| (a, Some(b)));
            let start = parse_time(start, zone.clone())?;
            let length = match end {
                Some(end) if end.trim_start_matches(['+', '-']).starts_with('P') => {
                    Some(parse_duration(end)?)
                }
                Some(end) => Some(start.until(&parse_time(end, zone.clone())?)),
                None => None,
            };
            found.push((start, length));
        }
    }
    Some(found)
}

fn time(component: &Component, name: &str, zones: &Zones) -> Option<Time> {
    times(component, name, zones)?.into_iter().next().map(|(time, _)| time)
}

// --- recurrence rules -------------------------------------------------------

struct Rule {
    text: String,
    frequency: String,
    interval: i64,
    count: i64,
    /// The end as written, and whether it was in UTC.
    until: Option<(NaiveDateTime, bool)>,
}

impl Rule {
    /// None for a rule without a frequency or with an end that is no date.
    fn parse(value: &str) -> Option<Self> {
        let mut rule =
            Rule { text: String::new(), frequency: String::new(), interval: 1, count: 0, until: None };
        for part in value.trim().split(';') {
            let Some((key, value)) = part.split_once('=') else { continue };
            let (key, value) = (key.trim().to_uppercase(), value.trim().to_uppercase());
            match key.as_str() {
                "UNTIL" => {
                    rule.until = Some(parse_wall(&value)?);
                    continue;
                }
                // Some calendars write COUNT=-1 for "no end".
                "COUNT" if value.starts_with('-') => continue,
                "COUNT" => rule.count = value.parse().unwrap_or(0),
                "INTERVAL" => rule.interval = value.parse().unwrap_or(1).max(1),
                "FREQ" => rule.frequency.clone_from(&value),
                "WKST" | "BYSETPOS" | "BYMONTH" | "BYMONTHDAY" | "BYYEARDAY" | "BYWEEKNO" | "BYDAY"
                | "BYHOUR" | "BYMINUTE" | "BYSECOND" => {}
                _ => continue,
            }
            if !rule.text.is_empty() {
                rule.text.push(';');
            }
            let _ = write!(rule.text, "{key}={value}");
        }
        (!rule.frequency.is_empty()).then_some(rule)
    }

    /// The rule's wall clock times from `low` to `high`. They are computed as if
    /// the wall clock were UTC, so a meeting stays at its hour when clocks
    /// change.
    fn expand(
        &self,
        start: NaiveDateTime,
        low: NaiveDateTime,
        high: NaiveDateTime,
    ) -> Option<Vec<NaiveDateTime>> {
        let start: DateTime<rrule::Tz> = rrule::Tz::UTC.from_utc_datetime(&start);
        let rule = self.text.parse::<RRule<Unvalidated>>().ok()?.validate(start).ok()?;
        let set = RRuleSet::new(start).rrule(rule).limit();
        let walls = set.into_iter().map(|time| time.naive_utc());
        Some(walls.take_while(|wall| *wall <= high).filter(|wall| *wall >= low).collect())
    }
}

#[derive(PartialEq)]
enum Verdict {
    Keep,
    /// Repeats every second or minute and would fill the window.
    Runaway,
    /// No occurrence can reach the window.
    Gone,
}

/// The most steps the expansion may walk for a rule in minutes or seconds.
const MAX_WALK: i64 = 200_000;

fn verdict(rule: &Rule, start: Option<i64>, window: (i64, i64)) -> Verdict {
    let step = match rule.frequency.as_str() {
        "SECONDLY" => rule.interval,
        "MINUTELY" => rule.interval.saturating_mul(60),
        _ => return Verdict::Keep,
    };
    let mut end = window.1;
    if let Some((until, _)) = rule.until {
        end = end.min(until.and_utc().timestamp());
    }
    if let (Some(start), true) = (start, rule.count > 0) {
        end = end.min(start.saturating_add((rule.count - 1).saturating_mul(step)));
    }
    if end < window.0 {
        return Verdict::Gone;
    }
    let first = start.map_or(window.0, |start| start.max(window.0));
    let steps = |from: i64| (end - from).div_euclid(step) + 1;
    if usize::try_from(steps(first)).is_ok_and(|steps| steps > MAX_EVENTS)
        || start.is_some_and(|start| steps(start) > MAX_WALK)
    {
        return Verdict::Runaway;
    }
    Verdict::Keep
}

// --- series -----------------------------------------------------------------

/// One VEVENT with its times read.
struct Entry<'c, 'a> {
    component: &'c Component<'a>,
    start: Time,
    end: Time,
    /// Which occurrence of the series it replaces; empty for the series itself.
    replaces: Vec<NaiveDateTime>,
    and_future: bool,
    /// How far a change to all later occurrences moves them.
    moved: Duration,
    sequence: i64,
}

impl<'c, 'a> Entry<'c, 'a> {
    fn read(component: &'c Component<'a>, zones: &Zones) -> Option<Self> {
        let start = time(component, "DTSTART", zones)?;
        let end = if component.all("DTEND").next().is_some() {
            time(component, "DTEND", zones)?
        } else if component.all("DURATION").next().is_some() {
            let length = parse_duration(component.raw("DURATION"))?;
            let whole_days = length.num_seconds() % 86_400 == 0;
            Time { wall: start.wall + length, is_date: start.is_date && whole_days, ..start.clone() }
        } else if start.is_date {
            Time { wall: start.wall + Duration::days(1), ..start.clone() }
        } else {
            start.clone()
        };
        let (start, end) = if start.is_date && end.is_date {
            (start, end)
        } else {
            let zone = start.zone.clone().or_else(|| end.zone.clone());
            (start.within(zone.as_ref()), end.within(zone.as_ref()))
        };
        let (start, end) = if start.utc() > end.utc() { (end, start) } else { (start, end) };

        let id = component.all("RECURRENCE-ID").next();
        let and_future = id.and_then(|id| id.param("RANGE")) == Some("THISANDFUTURE");
        let id = if id.is_some() { Some(time(component, "RECURRENCE-ID", zones)?) } else { None };
        let moved = match &id {
            Some(id) if and_future => id.clone().within(start.zone.as_ref()).until(&start),
            _ => Duration::zero(),
        };
        Some(Entry {
            component,
            start,
            end,
            replaces: id.map_or(Vec::new(), |id| id.ids()),
            and_future,
            moved,
            sequence: component.raw("SEQUENCE").parse().unwrap_or(-1),
        })
    }

    fn occurrence(&self, start: Time, end: Time) -> Occurrence<'c, 'a> {
        Occurrence { component: self.component, start, end }
    }
}

pub struct Occurrence<'c, 'a> {
    pub component: &'c Component<'a>,
    pub start: Time,
    pub end: Time,
}

impl Occurrence<'_, '_> {
    fn is_within(&self, (from, to): (NaiveDateTime, NaiveDateTime)) -> bool {
        let (start, end) = (self.start.utc(), self.end.utc());
        if start == end { from <= start && start < to } else { start < to && from < end }
    }
}

/// The occurrences of one series, or None when it is malformed. `entries` share
/// a UID: at most one is the series, the others replace single occurrences.
#[expect(clippy::too_many_lines, reason = "one step after the other, on the same data")]
fn expand<'c, 'a>(
    components: &[&'c Component<'a>],
    zones: &Zones,
    span: (NaiveDateTime, NaiveDateTime),
) -> Option<Vec<Occurrence<'c, 'a>>> {
    let mut series: Option<Entry> = None;
    let mut changes: Vec<Entry> = Vec::new();
    for component in components {
        let entry = Entry::read(component, zones)?;
        if !entry.replaces.is_empty() {
            changes.push(entry);
        } else if series.as_ref().is_none_or(|known| entry.sequence > known.sequence) {
            series = Some(entry);
        }
    }
    // The newest version of each changed occurrence, by every name it goes by.
    let mut latest: HashMap<NaiveDateTime, usize> = HashMap::new();
    for (index, change) in changes.iter().enumerate() {
        for id in &change.replaces {
            let newest = latest.entry(*id).or_insert(index);
            if change.sequence > changes[*newest].sequence {
                *newest = index;
            }
        }
    }

    let mut found = Vec::new();
    let mut used: HashSet<usize> = HashSet::new();
    let mut skipped: HashSet<NaiveDateTime> = HashSet::new();
    if let Some(series) = &series {
        let exceptions = times(series.component, "EXDATE", zones)?;
        let extra = times(series.component, "RDATE", zones)?;
        let listed = || exceptions.iter().chain(&extra).map(|(time, _)| time);
        let all_days = series.start.is_date && listed().all(|time| time.is_date);
        let zone =
            [&series.start, &series.end].into_iter().chain(listed()).find_map(|time| time.zone.clone());
        let start = series.start.clone().within(zone.as_ref());
        let skipped_days: HashSet<NaiveDate> =
            exceptions.iter().filter(|(time, _)| time.is_date).map(|(time, _)| time.wall.date()).collect();
        skipped.extend(exceptions.iter().flat_map(|(time, _)| time.ids()));
        let lengths: HashMap<NaiveDateTime, Duration> = extra
            .iter()
            .filter_map(|(time, length)| length.map(|length| (time, length)))
            .flat_map(|(time, length)| time.ids().into_iter().map(move |id| (id, length)))
            .collect();

        let mut future: Vec<&Entry> = changes.iter().filter(|change| change.and_future).collect();
        future.sort_by_key(|change| change.replaces[0]);
        // Wide enough for every occurrence that reaches into the span; the
        // exact test comes last.
        let reach = std::iter::once(series)
            .chain(future.iter().copied())
            .map(|entry| entry.start.until(&entry.end) + entry.moved.abs())
            .max()
            .unwrap_or_default()
            + Duration::days(2);
        let (low, high) = (span.0 - reach, span.1 + reach);

        let mut walls: Vec<NaiveDateTime> =
            extra.into_iter().map(|(time, _)| in_zone(time, zone.as_ref()).wall).collect();
        let mut last_until = None;
        for property in series.component.all("RRULE") {
            let rule = Rule::parse(property.value)?;
            // An end is meant in UTC when the series has a time zone, whether
            // the feed says so or not, and on the wall clock when it has none.
            let until = rule.until.map(|(until, _)| match &zone {
                _ if all_days => until.date().and_time(NaiveTime::MIN),
                Some(zone) => zone.to_wall(until),
                None => until,
            });
            last_until = last_until.max(until);
            walls.extend(rule.expand(start.wall, low, until.map_or(high, |until| until.min(high)))?);
        }
        if last_until.is_none_or(|until| start.wall <= until) {
            walls.push(start.wall);
        }

        let mut seen = HashSet::new();
        for wall in walls.into_iter().filter(|wall| (low..=high).contains(wall)) {
            let begin = Time::new(wall, zone.clone());
            let ids = begin.ids();
            if !seen.insert(wall)
                || skipped_days.contains(&wall.date())
                || ids.iter().any(|id| skipped.contains(id))
            {
                continue;
            }
            let occurrence = if let Some(&index) = ids.iter().rev().find_map(|id| latest.get(id)) {
                if !used.insert(index) {
                    continue;
                }
                let change = &changes[index];
                change.occurrence(change.start.clone(), change.end.clone())
            } else {
                let source = future.iter().rev().find(|change| change.replaces[0] < ids[0]);
                let source = source.copied().unwrap_or(series);
                let length = ids.iter().rev().find_map(|id| lengths.get(id).copied());
                let length = length.unwrap_or_else(|| source.start.until(&source.end));
                let is_date = series.start.is_date;
                let begin = Time { wall: begin.wall + source.moved, is_date, ..begin };
                let end = Time { wall: begin.wall + length, ..begin.clone() };
                source.occurrence(begin, end)
            };
            if occurrence.is_within(span) {
                found.push(occurrence);
            }
        }
    }
    let current: HashSet<usize> = latest.values().copied().collect();
    for (index, change) in changes.iter().enumerate() {
        let is_skipped = change.replaces.iter().any(|id| skipped.contains(id));
        if current.contains(&index) && !used.contains(&index) && !is_skipped {
            let occurrence = change.occurrence(change.start.clone(), change.end.clone());
            if occurrence.is_within(span) {
                found.push(occurrence);
            }
        }
    }
    Some(found)
}

/// Into the series' own time zone, where its rules are computed.
fn in_zone(time: Time, zone: Option<&Zone>) -> Time {
    match (&time.zone, zone) {
        (Some(from), Some(to)) if from != to => Time::new(to.to_wall(time.utc()), zone.cloned()),
        _ => time.within(zone),
    }
}

#[derive(Default)]
pub struct Expansion<'c, 'a> {
    pub occurrences: Vec<Occurrence<'c, 'a>>,
    pub runaway: usize,
    pub malformed: usize,
}

/// Every occurrence in the window, in the order of the feed.
pub fn occurrences<'c, 'a>(calendars: &'c Component<'a>, window: (i64, i64)) -> Expansion<'c, 'a> {
    let utc = |epoch: i64| DateTime::from_timestamp(epoch, 0).unwrap_or_default().naive_utc();
    let span = (utc(window.0), utc(window.1));
    let zones = Zones::read(calendars, span.1 + Duration::days(400));
    let mut out = Expansion::default();
    let mut order: Vec<Vec<&Component>> = Vec::new();
    let mut by_uid: HashMap<String, usize> = HashMap::new();
    for event in calendars.children("VCALENDAR").flat_map(|calendar| calendar.children("VEVENT")) {
        let rules: Vec<Option<Rule>> = event.all("RRULE").map(|rule| Rule::parse(rule.value)).collect();
        if rules.iter().any(Option::is_none) {
            out.malformed += 1;
            continue;
        }
        let start = time(event, "DTSTART", &zones).map(|time| time.epoch());
        let verdicts: Vec<Verdict> =
            rules.iter().flatten().map(|rule| verdict(rule, start, window)).collect();
        if verdicts.contains(&Verdict::Runaway) {
            out.runaway += 1;
            continue;
        }
        if !verdicts.is_empty() && verdicts.iter().all(|verdict| *verdict == Verdict::Gone) {
            continue;
        }
        let uid = event.text("UID");
        if uid.is_empty() {
            order.push(vec![event]);
        } else {
            let index = *by_uid.entry(uid).or_insert(order.len());
            if index == order.len() {
                order.push(Vec::new());
            }
            order[index].push(event);
        }
    }
    for components in &order {
        match expand(components, &zones, span) {
            Some(found) => out.occurrences.extend(found),
            None => out.malformed += 1,
        }
    }
    out
}
