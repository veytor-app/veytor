//! The candidate's calendar file (interview scheduling spec §7.5): one RFC 5545 event with two
//! alarms. It takes only what it may hold, so it can carry no link, token, or address.

use jiff::Timestamp;
use jiff::tz::TimeZone;

/// The longest content line, in bytes, without its line break (RFC 5545 §3.1).
const LINE: usize = 75;

/// No `Debug`: the summary is staff free text and the URL opens the meeting.
pub struct CalendarEntry<'a> {
    /// `<event ID>@<deployment host>`.
    pub uid: &'a str,
    pub stamp: Timestamp,
    pub starts_at: Timestamp,
    pub ends_at: Timestamp,
    pub summary: &'a str,
    pub description: &'a str,
    pub video_url: Option<&'a str>,
}

fn utc(instant: Timestamp) -> String {
    instant
        .to_zoned(TimeZone::UTC)
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string()
}

/// A `TEXT` value (RFC 5545 §3.3.11). Other control characters are dropped.
fn text(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.replace("\r\n", "\n").chars() {
        match character {
            '\\' | ';' | ',' => {
                escaped.push('\\');
                escaped.push(character);
            }
            '\n' | '\r' => escaped.push_str("\\n"),
            '\t' => escaped.push('\t'),
            other if other.is_control() => {}
            other => escaped.push(other),
        }
    }
    escaped
}

/// Appends one content line, folded so that no character is split.
fn push(file: &mut String, line: &str) {
    let mut length = 0;
    for character in line.chars() {
        if length + character.len_utf8() > LINE {
            file.push_str("\r\n ");
            length = 1;
        }
        file.push(character);
        length += character.len_utf8();
    }
    file.push_str("\r\n");
}

pub fn calendar_file(entry: &CalendarEntry<'_>) -> String {
    let mut file = String::new();
    let summary = text(entry.summary);
    for line in [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//Veytor//Interview scheduling//EN",
        "METHOD:PUBLISH",
        "BEGIN:VEVENT",
    ] {
        push(&mut file, line);
    }
    push(&mut file, &format!("UID:{}", text(entry.uid)));
    push(&mut file, &format!("DTSTAMP:{}", utc(entry.stamp)));
    push(&mut file, &format!("DTSTART:{}", utc(entry.starts_at)));
    push(&mut file, &format!("DTEND:{}", utc(entry.ends_at)));
    push(&mut file, &format!("SUMMARY:{summary}"));
    push(
        &mut file,
        &format!("DESCRIPTION:{}", text(entry.description)),
    );
    // A provider's URL holds no line break; one that did would add a property.
    if let Some(url) = entry
        .video_url
        .filter(|url| !url.chars().any(char::is_control))
    {
        push(&mut file, &format!("URL:{url}"));
        push(&mut file, &format!("LOCATION:{}", text(url)));
    }
    for trigger in ["-PT24H", "-PT1H"] {
        push(&mut file, "BEGIN:VALARM");
        push(&mut file, "ACTION:DISPLAY");
        push(&mut file, &format!("DESCRIPTION:{summary}"));
        push(&mut file, &format!("TRIGGER:{trigger}"));
        push(&mut file, "END:VALARM");
    }
    push(&mut file, "END:VEVENT");
    push(&mut file, "END:VCALENDAR");
    file
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn entry<'a>(summary: &'a str, video_url: Option<&'a str>) -> CalendarEntry<'a> {
        let at = |text: &str| text.parse::<Timestamp>().unwrap();
        CalendarEntry {
            uid: "0192@hire.example.test",
            stamp: at("2027-03-01T08:00:00Z"),
            starts_at: at("2027-03-02T10:00:00Z"),
            ends_at: at("2027-03-02T11:00:00Z"),
            summary,
            description: "Acme, Inc.\nEngineer; backend",
            video_url,
        }
    }

    #[test]
    fn one_published_event_with_utc_times_and_two_alarms() {
        let file = calendar_file(&entry("Talk", Some("https://meet.example.test/abc")));
        assert_eq!(
            file,
            [
                "BEGIN:VCALENDAR",
                "VERSION:2.0",
                "PRODID:-//Veytor//Interview scheduling//EN",
                "METHOD:PUBLISH",
                "BEGIN:VEVENT",
                "UID:0192@hire.example.test",
                "DTSTAMP:20270301T080000Z",
                "DTSTART:20270302T100000Z",
                "DTEND:20270302T110000Z",
                "SUMMARY:Talk",
                "DESCRIPTION:Acme\\, Inc.\\nEngineer\\; backend",
                "URL:https://meet.example.test/abc",
                "LOCATION:https://meet.example.test/abc",
                "BEGIN:VALARM",
                "ACTION:DISPLAY",
                "DESCRIPTION:Talk",
                "TRIGGER:-PT24H",
                "END:VALARM",
                "BEGIN:VALARM",
                "ACTION:DISPLAY",
                "DESCRIPTION:Talk",
                "TRIGGER:-PT1H",
                "END:VALARM",
                "END:VEVENT",
                "END:VCALENDAR",
                "",
            ]
            .join("\r\n")
        );
        assert!(!calendar_file(&entry("Talk", None)).contains("URL:"));
    }

    proptest! {
        /// No free text can add a line of its own, and every line fits.
        #[test]
        fn free_text_stays_inside_its_property(summary in "\\PC{0,200}|[\r\n:;a-zé ]{0,200}") {
            let file = calendar_file(&entry(&summary, None));
            let unfolded = file.replace("\r\n ", "");
            prop_assert_eq!(unfolded.matches("\r\n").count(), 23);
            prop_assert!(file.split("\r\n").all(|line| line.len() <= LINE));
            prop_assert!(!file.replace("\r\n", "").contains(['\r', '\n']));
        }
    }
}
