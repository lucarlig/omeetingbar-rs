//! The repeat rules of calendar feeds: RRULE in RFC 5545.

use crate::ical::parse_wall;
use jiff::civil::{Date, DateTime, Weekday};
use jiff::{SignedDuration, Span, ToSpan};
use std::ops::RangeInclusive;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Every {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

#[derive(Clone)]
pub struct Rule {
    pub every: Every,
    pub interval: i64,
    pub count: Option<i64>,
    /// The end as written: in UTC or not depends on the meeting.
    pub until: Option<DateTime>,
    week_start: Weekday,
    // Numbers below zero count from the end.
    months: Vec<i64>,
    weeks: Vec<i64>,
    year_days: Vec<i64>,
    month_days: Vec<i64>,
    /// 0 for every such day, 2 for the second one of the month or year.
    weekdays: Vec<(i64, Weekday)>,
    hours: Vec<i64>,
    minutes: Vec<i64>,
    seconds: Vec<i64>,
    positions: Vec<i64>,
}

impl Rule {
    /// None for a rule that makes no sense.
    pub fn parse(text: &str) -> Option<Self> {
        let mut rule = Rule {
            every: Every::Year,
            interval: 1,
            count: None,
            until: None,
            week_start: Weekday::Monday,
            months: Vec::new(),
            weeks: Vec::new(),
            year_days: Vec::new(),
            month_days: Vec::new(),
            weekdays: Vec::new(),
            hours: Vec::new(),
            minutes: Vec::new(),
            seconds: Vec::new(),
            positions: Vec::new(),
        };
        let mut every = None;
        for part in text.split(';') {
            let Some((key, value)) = part.split_once('=') else { continue };
            let value = value.trim().to_uppercase();
            match key.trim().to_uppercase().as_str() {
                "FREQ" => every = Some(frequency(&value)?),
                "INTERVAL" => rule.interval = i64::from(value.parse::<u16>().ok()?.max(1)),
                // Some calendars write COUNT=-1 for "no end".
                "COUNT" if value.starts_with('-') => {}
                "COUNT" => rule.count = Some(value.parse::<u32>().ok()?.into()),
                "UNTIL" => rule.until = Some(parse_wall(&value)?.0),
                "WKST" => rule.week_start = weekday(&value)?,
                "BYMONTH" => rule.months = numbers(&value, 1..=12)?,
                "BYWEEKNO" => rule.weeks = signed(&value, 53)?,
                "BYYEARDAY" => rule.year_days = signed(&value, 366)?,
                "BYMONTHDAY" => rule.month_days = signed(&value, 31)?,
                "BYDAY" => rule.weekdays = value.split(',').map(nth_weekday).collect::<Option<_>>()?,
                "BYHOUR" => rule.hours = numbers(&value, 0..=23)?,
                "BYMINUTE" => rule.minutes = numbers(&value, 0..=59)?,
                "BYSECOND" => rule.seconds = numbers(&value, 0..=59)?,
                "BYSETPOS" => rule.positions = signed(&value, 366)?,
                _ => {}
            }
        }
        rule.every = every?;
        Some(rule)
    }

    /// The rule's times from `low` to `high`. They are on the wall clock, so a
    /// meeting stays at its hour when clocks change.
    pub fn expand(&self, start: DateTime, low: DateTime, high: DateTime) -> Vec<DateTime> {
        let rule = self.filled_in(start);
        let mut found = Vec::new();
        let mut left = self.count.unwrap_or(i64::MAX);
        for turn in rule.first_turn(start, low).. {
            let Some(first) = rule.turn(start, turn).filter(|first| *first <= high) else { break };
            for time in rule.times(first) {
                if time < start {
                    continue;
                }
                if time > high || left == 0 {
                    return found;
                }
                left -= 1;
                if time >= low {
                    found.push(time);
                }
            }
        }
        found
    }

    /// What the rule leaves open is as in the first meeting.
    fn filled_in(&self, start: DateTime) -> Self {
        let mut rule = self.clone();
        let no_days = [&self.weeks, &self.year_days, &self.month_days].iter().all(|by| by.is_empty());
        if no_days && self.weekdays.is_empty() {
            match self.every {
                Every::Year if self.months.is_empty() => {
                    rule.months.push(start.month().into());
                    rule.month_days.push(start.day().into());
                }
                Every::Year | Every::Month => rule.month_days.push(start.day().into()),
                Every::Week => rule.weekdays.push((0, start.weekday())),
                _ => {}
            }
        }
        for (by, unit, value) in [
            (&mut rule.hours, Every::Hour, start.hour()),
            (&mut rule.minutes, Every::Minute, start.minute()),
            (&mut rule.seconds, Every::Second, start.second()),
        ] {
            if by.is_empty() && self.every > unit {
                by.push(value.into());
            }
        }
        rule
    }

    /// The last turn that is surely before `low`. A count needs them all.
    fn first_turn(&self, start: DateTime, low: DateTime) -> i64 {
        if self.count.is_some() || low <= start {
            return 0;
        }
        let years = i64::from(low.year() - start.year());
        let passed = match self.every {
            Every::Year => years,
            Every::Month => years * 12 + i64::from(low.month() - start.month()),
            every => low.duration_since(start).as_secs() / every.seconds(),
        };
        (passed / self.interval - 1).max(0)
    }

    /// When a turn begins: the year, month, week, day, hour, minute or second.
    fn turn(&self, start: DateTime, turn: i64) -> Option<DateTime> {
        let steps = turn.checked_mul(self.interval)?;
        let day = start.start_of_day();
        let (first, step) = match self.every {
            Every::Year => (day.first_of_year(), Span::new().try_years(steps).ok()?),
            Every::Month => (day.first_of_month(), Span::new().try_months(steps).ok()?),
            // The first week begins with the first meeting.
            Every::Week if turn == 0 => return Some(day),
            Every::Week => {
                let since = i64::from(day.weekday().since(self.week_start));
                (day.checked_sub(since.days()).ok()?, Span::new().try_weeks(steps).ok()?)
            }
            every => {
                let past = match every {
                    Every::Day => 0,
                    Every::Hour => i64::from(start.hour()) * 3600,
                    Every::Minute => i64::from(start.hour()) * 3600 + i64::from(start.minute()) * 60,
                    _ => start.duration_since(day).as_secs(),
                };
                let seconds = steps.checked_mul(every.seconds())?.checked_add(past)?;
                return day.checked_add(SignedDuration::from_secs(seconds)).ok();
            }
        };
        first.checked_add(step).ok()
    }

    /// The times of the turn that begins at `first`, in order.
    fn times(&self, first: DateTime) -> Vec<DateTime> {
        let date = first.date();
        let days = match self.every {
            Every::Year => date.days_in_year(),
            Every::Month => date.days_in_month().into(),
            Every::Week => i16::from(7 - date.weekday().since(self.week_start)),
            _ => 1,
        };
        let days: Vec<Date> =
            date.series(1.day()).take(days.unsigned_abs().into()).filter(|day| self.has_day(*day)).collect();
        if days.is_empty() {
            return Vec::new();
        }
        // A turn shorter than a day has its own hour, one shorter than an hour
        // its own minute.
        let of = |by: &[i64], unit: Every, own: i8| {
            let own = i64::from(own);
            let mut values = if self.every > unit {
                by.to_vec()
            } else if by.is_empty() || by.contains(&own) {
                vec![own]
            } else {
                Vec::new()
            };
            values.sort_unstable();
            values.dedup();
            values
        };
        let hours = of(&self.hours, Every::Hour, first.hour());
        let minutes = of(&self.minutes, Every::Minute, first.minute());
        let seconds = of(&self.seconds, Every::Second, first.second());
        let mut times = Vec::new();
        for day in days {
            let day = day.at(0, 0, 0, 0);
            for hour in &hours {
                for minute in &minutes {
                    for second in &seconds {
                        let passed = SignedDuration::from_secs(hour * 3600 + minute * 60 + second);
                        times.push(day.saturating_add(passed));
                    }
                }
            }
        }
        if self.positions.is_empty() {
            return times;
        }
        let picked = |index: usize| has(&self.positions, index, times.len());
        (0..times.len()).filter(|index| picked(index + 1)).map(|index| times[index]).collect()
    }

    fn has_day(&self, day: Date) -> bool {
        let of_year = [day.day_of_year(), day.days_in_year()].map(i16::unsigned_abs);
        let of_month = [day.day(), day.days_in_month()].map(|n| u16::from(n.unsigned_abs()));
        let is_any =
            |by: &[i64], [number, count]: [u16; 2]| by.is_empty() || has(by, number.into(), count.into());
        (self.months.is_empty() || self.months.contains(&day.month().into()))
            && is_any(&self.year_days, of_year)
            && is_any(&self.month_days, of_month)
            && (self.weeks.is_empty() || is_any(&self.weeks, self.week(day)))
            && (self.weekdays.is_empty()
                || self.weekdays.iter().any(|(nth, weekday)| {
                    // The second Monday is the one with the 2nd group of 7 days.
                    let is_nth = |[number, count]: [u16; 2]| {
                        *nth == i64::from((number - 1) / 7 + 1)
                            || *nth == -i64::from((count - number) / 7 + 1)
                    };
                    *weekday == day.weekday()
                        && match self.every {
                            _ if *nth == 0 => true,
                            Every::Month => is_nth(of_month),
                            Every::Year if !self.months.is_empty() => is_nth(of_month),
                            Every::Year => is_nth(of_year),
                            _ => true,
                        }
                }))
    }

    /// The number of the day's week, and how many its year has. A week belongs to
    /// the year that has most of its days.
    fn week(&self, day: Date) -> [u16; 2] {
        let middle = |day: Date| {
            let since = i64::from(day.weekday().since(self.week_start));
            day.saturating_add((3 - since).days())
        };
        let number = |middle: Date| (middle.day_of_year().unsigned_abs() - 1) / 7 + 1;
        let middle_day = middle(day);
        // December 28 is always in the last week.
        let last = middle_day.last_of_year().saturating_sub(3.days());
        [number(middle_day), number(middle(last))]
    }
}

impl Every {
    /// For the units that always have the same length.
    pub fn seconds(self) -> i64 {
        match self {
            Every::Second => 1,
            Every::Minute => 60,
            Every::Hour => 3600,
            Every::Day => 86_400,
            _ => 604_800,
        }
    }
}

/// True for the number, from 1 to `count`, or for what it is from the end.
fn has(by: &[i64], number: usize, count: usize) -> bool {
    let as_number = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
    by.contains(&as_number(number)) || by.contains(&(as_number(number) - as_number(count) - 1))
}

fn frequency(text: &str) -> Option<Every> {
    Some(match text {
        "SECONDLY" => Every::Second,
        "MINUTELY" => Every::Minute,
        "HOURLY" => Every::Hour,
        "DAILY" => Every::Day,
        "WEEKLY" => Every::Week,
        "MONTHLY" => Every::Month,
        "YEARLY" => Every::Year,
        _ => return None,
    })
}

fn weekday(text: &str) -> Option<Weekday> {
    let index = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].iter().position(|day| *day == text)?;
    Weekday::from_monday_zero_offset(i8::try_from(index).ok()?).ok()
}

/// "MO", "2MO" or "-1MO".
fn nth_weekday(text: &str) -> Option<(i64, Weekday)> {
    let text = text.trim();
    let (nth, day) = text.split_at_checked(text.len().checked_sub(2)?)?;
    let nth = if nth.is_empty() { 0 } else { signed(nth, 53)?[0] };
    Some((nth, weekday(day)?))
}

fn numbers(text: &str, allowed: RangeInclusive<i64>) -> Option<Vec<i64>> {
    text.split(',').map(|n| n.trim().parse().ok().filter(|n| allowed.contains(n))).collect()
}

fn signed(text: &str, most: i64) -> Option<Vec<i64>> {
    numbers(text, -most..=most).filter(|numbers| !numbers.contains(&0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    /// The first times of a rule, as text.
    fn first(rule: &str, start: DateTime, count: usize) -> String {
        let times = Rule::parse(rule).unwrap().expand(start, start, DateTime::MAX.min(start + 30.years()));
        let times: Vec<String> =
            times.iter().take(count).map(|at| at.strftime("%y%m%d-%H%M").to_string()).collect();
        times.join(" ")
    }

    #[test]
    fn rules_from_the_rfc() {
        let start = date(1997, 9, 2).at(9, 0, 0, 0);
        for (rule, expected) in [
            ("FREQ=DAILY;INTERVAL=10;COUNT=3", "970902-0900 970912-0900 970922-0900"),
            ("FREQ=WEEKLY;INTERVAL=2;WKST=SU;BYDAY=TU,TH;COUNT=3", "970902-0900 970904-0900 970916-0900"),
            ("FREQ=MONTHLY;BYDAY=-1MO", "970929-0900 971027-0900 971124-0900"),
            ("FREQ=MONTHLY;BYMONTHDAY=-3", "970928-0900 971029-0900 971128-0900"),
            ("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-2", "970929-0900 971030-0900 971127-0900"),
            ("FREQ=YEARLY;BYDAY=20MO", "980518-0900 990517-0900 000515-0900"),
            ("FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO", "980511-0900 990517-0900 000515-0900"),
            ("FREQ=YEARLY;INTERVAL=3;BYYEARDAY=1,100,200", "000101-0900 000409-0900 000718-0900"),
            ("FREQ=MINUTELY;INTERVAL=20;BYHOUR=9,16", "970902-0900 970902-0920 970902-0940"),
            ("FREQ=MONTHLY;BYDAY=FR;BYMONTHDAY=13", "980213-0900 980313-0900 981113-0900"),
        ] {
            assert_eq!(first(rule, start, 3), expected, "{rule}");
        }
        // Not in months without that day.
        let start = date(2026, 1, 31).at(8, 30, 0, 0);
        assert_eq!(first("FREQ=MONTHLY", start, 3), "260131-0830 260331-0830 260531-0830");
        let start = date(2024, 2, 29).at(8, 30, 0, 0);
        assert_eq!(first("FREQ=YEARLY", start, 2), "240229-0830 280229-0830");
    }

    #[test]
    fn strange_rules_end() {
        for rule in [
            "",
            "FREQ=OFTEN",
            "FREQ=DAILY;BYMONTH=13",
            "FREQ=DAILY;BYDAY=XX",
            "FREQ=DAILY;BYDAY=é",
            "FREQ=DAILY;BYSETPOS=0",
        ] {
            assert!(Rule::parse(rule).is_none(), "{rule}");
        }
        let never = Rule::parse("FREQ=YEARLY;INTERVAL=65535;BYMONTH=2;BYMONTHDAY=31").unwrap();
        assert_eq!(never.expand(DateTime::MIN, DateTime::MIN, DateTime::MAX), []);
        for unit in ["YEARLY", "MONTHLY", "WEEKLY", "DAILY"] {
            let rule = Rule::parse(&format!("FREQ={unit};INTERVAL=0")).unwrap();
            assert!(rule.expand(DateTime::MAX, DateTime::MIN, DateTime::MAX).len() <= 1, "{unit}");
        }
    }
}
