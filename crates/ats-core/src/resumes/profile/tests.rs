use proptest::prelude::*;
use serde_json::{Value, json};

use super::*;

fn received() -> Month {
    Month::new(2026, 6).expect("month")
}

fn profile(value: Value) -> ParsedProfile {
    serde_json::from_value(value).expect("profile")
}

fn window(start: &str, end: Option<&str>) -> Value {
    json!({ "start": start, "end": end })
}

fn skill_windows(windows: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
    let windows: Vec<Value> = windows.iter().map(|(s, e)| window(s, *e)).collect();
    let normalized = normalize(
        profile(json!({ "version": 1, "skills": [{ "name": "Rust", "windows": windows }] })),
        received(),
    );
    normalized.skills[0]
        .windows
        .iter()
        .map(|w| (w.start.clone(), w.end.clone()))
        .collect()
}

fn owned(start: &str, end: Option<&str>) -> (String, Option<String>) {
    (start.to_owned(), end.map(str::to_owned))
}

#[test]
fn a_month_after_the_day_of_receipt_is_clamped_to_it() {
    assert_eq!(
        skill_windows(&[("2027-01", Some("2030-12"))]),
        [owned("2026-06", Some("2026-06"))]
    );
}

#[test]
fn a_window_that_starts_after_it_ends_is_dropped() {
    assert_eq!(skill_windows(&[("2024-05", Some("2024-04"))]), []);
}

#[test]
fn overlapping_windows_are_merged_and_sorted() {
    assert_eq!(
        skill_windows(&[
            ("2022-03", None),
            ("2019-01", Some("2019-06")),
            ("2018-02", Some("2019-01")),
            ("2023-01", Some("2024-01")),
            ("2020-01", Some("2020-02")),
        ]),
        [
            owned("2018-02", Some("2019-06")),
            owned("2020-01", Some("2020-02")),
            owned("2022-03", None),
        ]
    );
}

#[test]
fn duplicate_skills_are_merged_and_nameless_entries_are_dropped() {
    let normalized = normalize(
        profile(json!({
            "version": 1,
            "positions": [
                { "title": "\u{3000}", "start": "2020-01" },
                { "title": "Engineer", "employer": " ", "start": "2020-01" },
                { "title": "Backwards", "start": "2021-01", "end": "2020-01" },
            ],
            "skills": [
                { "name": "Ｒust  Lang", "windows": [window("2020-01", Some("2020-02"))] },
                { "name": "   " },
                { "name": "rust lang", "windows": [window("2021-01", None)] },
            ],
            "languages": [{ "language": " " }, { "language": "English" }],
        })),
        received(),
    );
    assert_eq!(normalized.positions.len(), 1);
    assert!(normalized.positions[0].employer.is_none());
    assert_eq!(normalized.skills.len(), 1);
    assert_eq!(normalized.skills[0].windows.len(), 2);
    assert_eq!(normalized.languages.len(), 1);
}

#[test]
fn experience_counts_overlapping_jobs_once() {
    let normalized = normalize(
        profile(json!({
            "version": 1,
            "positions": [
                { "title": "A", "start": "2020-01", "end": "2020-12" },
                { "title": "B", "start": "2020-07", "end": "2021-06" },
                { "title": "C", "start": "2026-01" },
            ],
        })),
        received(),
    );
    assert_eq!(experience_months(&normalized, received()), 18 + 6);
}

#[test]
fn a_skill_was_last_used_at_its_latest_end_or_on_receipt_while_current() {
    let skill = |windows: Value| -> ProfileSkill {
        serde_json::from_value(json!({ "name": "Rust", "windows": windows })).expect("skill")
    };
    let ended = skill(json!([window("2018-01", Some("2019-03"))]));
    assert_eq!(last_used(&ended, received()), Month::new(2019, 3));
    let current = skill(json!([window("2018-01", None)]));
    assert_eq!(last_used(&current, received()), Some(received()));
    assert_eq!(last_used(&skill(json!([])), received()), None);
}

#[test]
fn the_schema_holds_the_limits_of_the_profile() {
    let schema = jsonschema::validator_for(&schema()).expect("schema");
    let valid = json!({
        "version": 1,
        "location": { "country_code": "BR", "city": "Recife" },
        "positions": [{ "title": "Engineer", "start": "2020-01", "end": null }],
        "skills": [{ "name": "Rust", "windows": [window("2020-01", Some("2021-01"))] }],
        "languages": [{ "language": "English", "level": "C1" }],
    });
    assert!(schema.is_valid(&valid));
    let long = "a".repeat(121);
    for invalid in [
        json!({ "version": 2, "positions": [], "skills": [], "languages": [] }),
        json!({ "version": 1, "positions": [], "skills": [], "languages": [], "name": "Ada" }),
        json!({ "version": 1, "positions": [], "skills": [{ "name": long, "windows": [] }], "languages": [] }),
        json!({ "version": 1, "positions": [], "skills": [{ "name": "", "windows": [] }], "languages": [] }),
        json!({ "version": 1, "positions": [{ "title": "E", "start": "2020-13" }], "skills": [], "languages": [] }),
        json!({ "version": 1, "positions": vec![json!({ "title": "E", "start": "2020-01" }); 31], "skills": [], "languages": [] }),
        json!({ "version": 1, "positions": [], "skills": vec![json!({ "name": "s", "windows": [] }); 101], "languages": [] }),
        json!({ "version": 1, "positions": [], "skills": [], "languages": vec![json!({ "language": "x" }); 11] }),
    ] {
        assert!(!schema.is_valid(&invalid), "{invalid}");
    }
}

proptest! {
    #[test]
    fn normalizing_is_bounded_ordered_and_stable(
        windows in prop::collection::vec((2000u16..2040, 1u8..=12, proptest::option::of((2000u16..2040, 1u8..=12))), 0..12)
    ) {
        let text = |y: u16, m: u8| format!("{y:04}-{m:02}");
        let windows: Vec<Value> = windows
            .into_iter()
            .map(|(y, m, end)| json!({ "start": text(y, m), "end": end.map(|(y, m)| text(y, m)) }))
            .collect();
        let once = normalize(
            profile(json!({ "version": 1, "skills": [{ "name": "Rust", "windows": windows }] })),
            received(),
        );
        let merged = &once.skills[0].windows;
        let bound = received().to_string();
        for w in merged {
            let end = w.end.clone().unwrap_or_else(|| bound.clone());
            prop_assert!(w.start <= end && end <= bound);
        }
        for pair in merged.windows(2) {
            prop_assert!(pair[0].end.as_ref().is_some_and(|end| end < &pair[1].start));
        }
        prop_assert!(normalize(once.clone(), received()) == once);
    }
}

#[test]
fn a_control_character_is_refused_on_reading_and_no_such_pattern_is_sent() {
    let sent = schema().to_string();
    assert!(!sent.contains("Cc}"), "{sent}");
    let whole = serde_json::json!({
        "version": 1,
        "location": { "country_code": "US", "postal_code": "1", "city": "Austin" },
        "positions": [{ "title": "Engineer", "employer": "Acme", "start": "2020-01" }],
        "skills": [{ "name": "Rust" }],
        "languages": [{ "language": "English", "level": "C1" }],
    });
    assert!(serde_json::from_value::<ParsedProfile>(whole.clone()).is_ok());
    for member in [
        "/location/country_code",
        "/location/postal_code",
        "/location/city",
        "/positions/0/title",
        "/positions/0/employer",
        "/skills/0/name",
        "/languages/0/language",
        "/languages/0/level",
    ] {
        let mut answer = whole.clone();
        *answer.pointer_mut(member).unwrap() = serde_json::json!("a\u{0}b");
        assert!(
            serde_json::from_value::<ParsedProfile>(answer).is_err(),
            "{member}"
        );
    }
}
