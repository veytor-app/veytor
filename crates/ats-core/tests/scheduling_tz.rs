//! The pinned time zone database (ADR 0023 A3).

use std::path::Path;

use ats_core::scheduling::tz;
use jiff::Timestamp;

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

#[test]
fn the_database_is_the_pinned_version() {
    // An update of `jiff-tzdb` changes this text, and then the differential test runs again.
    assert_eq!(tz::DATABASE_VERSION, "2026f");
    assert_eq!(jiff_tzdb::VERSION, Some(tz::DATABASE_VERSION));
}

#[test]
fn converts_the_hand_checked_instants() {
    let zone = tz::zone("America/New_York").unwrap();
    for (instant, wall) in [
        ("2026-03-08T06:00:00Z", "2026-03-08T01:00:00"),
        ("2026-03-08T06:45:00Z", "2026-03-08T01:45:00"),
        ("2026-03-08T07:00:00Z", "2026-03-08T03:00:00"),
        ("2026-11-01T05:00:00Z", "2026-11-01T01:00:00"),
        ("2026-11-01T06:00:00Z", "2026-11-01T01:00:00"),
        ("2026-11-01T07:00:00Z", "2026-11-01T02:00:00"),
    ] {
        assert_eq!(zone.wall_clock(at(instant)).to_string(), wall, "{instant}");
    }
}

#[test]
fn an_unknown_name_is_refused_with_its_code() {
    for name in ["Mars/Olympus_Mons", "", "+03:00", "/etc/localtime"] {
        let error = tz::zone(name).unwrap_err();
        assert_eq!(error.code(), "scheduling.time_zone_unknown", "{name}");
    }
}

#[test]
fn a_name_is_returned_in_the_database_spelling() {
    assert_eq!(
        tz::zone("america/sao_paulo").unwrap().name(),
        "America/Sao_Paulo"
    );
}

/// The zone database of the host must never decide a slot.
#[test]
fn nothing_in_scheduling_reads_the_time_zones_of_the_host_or_the_database() {
    const FORBIDDEN: [&str; 7] = [
        "TimeZone::get",
        "TimeZone::system",
        "TimeZone::try_system",
        "AT TIME ZONE",
        "in_tz(",
        "intz(",
        "Zoned::now",
    ];
    fn scan(directory: &Path, seen: &mut usize) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan(&path, seen);
                continue;
            }
            *seen += 1;
            let text = std::fs::read_to_string(&path).unwrap().to_uppercase();
            for call in FORBIDDEN {
                assert!(
                    !text.contains(&call.to_uppercase()),
                    "{} uses {call}",
                    path.display()
                );
            }
        }
    }
    let mut seen = 0;
    scan(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/scheduling"),
        &mut seen,
    );
    assert!(seen >= 3, "the scan found only {seen} files");
}
