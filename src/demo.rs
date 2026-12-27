//! Made-up meetings for trying the plugin without a calendar.

use chrono::{Days, Duration, NaiveTime};

use crate::event::{Details, Event, local_epoch, local_time, midnight};
use crate::lang::message;

/// Days from today, start, minutes, title, link, location.
type Row = (u64, (u32, u32), i64, &'static str, &'static str, &'static str);

const SCHEDULE: [Row; 7] = [
    (0, (9, 30), 15, "demoStandup", "Join: https://meet.google.com/aaa-bbbb-ccc", ""),
    (0, (14, 0), 60, "demoSprintReview", "Video: https://meet.google.com/ddd-eeee-fff", ""),
    (0, (11, 0), 30, "demoPartner", "https://teams.microsoft.com/l/meetup-join/demo", ""),
    (0, (16, 30), 30, "demoOneOnOne", "", "demoRoom"),
    (0, (0, 0), ALL_DAY, "demoVacation", "", ""),
    (1, (11, 0), 45, "demoCustomer", "https://example.zoom.us/j/1234567890", ""),
    (1, (15, 0), 30, "demoCommunity", "Room: https://meet.jit.si/omeetingbar-demo", ""),
];
const ALL_DAY: i64 = 0;

pub fn events(now: i64) -> Vec<Event> {
    let today = local_time(now).date();
    let event = |(days, (hour, minute), minutes, title, link, location): Row| {
        let day = today + Days::new(days);
        let start = day.and_time(NaiveTime::MIN) + Duration::minutes(i64::from(hour * 60 + minute));
        let start = local_epoch(start);
        let end = if minutes == ALL_DAY { midnight(day + Days::new(1)) } else { start + minutes * 60 };
        let location = if location.is_empty() { String::new() } else { message(location, &[]) };
        let details = Details {
            // From the key, not the title: the id must survive a new language.
            uid: &format!("omeetingbar-demo-{}", title.to_lowercase()),
            title: &message(title, &[]),
            location: &location,
            description: link,
            calendar: "Demo",
            all_day: minutes == ALL_DAY,
            ..Details::default()
        };
        Event::new(&details, start, end)
    };
    SCHEDULE.into_iter().map(event).collect()
}
