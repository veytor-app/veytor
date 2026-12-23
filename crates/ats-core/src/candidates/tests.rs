use proptest::prelude::*;

use super::*;

fn draft(full_name: &str, email: &str) -> CandidateDraft {
    CandidateDraft {
        full_name: full_name.to_owned(),
        email: Some(email.to_owned()),
        phone: None,
        phone_country_code: None,
        tax_id: None,
        linkedin_url: None,
        postal_code: None,
        country_code: None,
        locale: None,
    }
}

fn keys() -> identity::DigestKeys {
    identity::DigestKeys::parse_for_tests("dGFsdm9yby10ZXN0LWlkZW50aXR5LWRpZ2VzdC1rZXk=").unwrap()
}

/// Validates in a unit of `country`.
fn validate_in(country: &str, draft: CandidateDraft) -> Result<ValidCandidate, Vec<FieldIssue>> {
    super::validate(
        draft,
        &ValidationContext {
            organization: OrganizationId::new(),
            unit_country: code(country),
            keys: &keys(),
        },
    )
}

fn validate(draft: CandidateDraft) -> Result<ValidCandidate, Vec<FieldIssue>> {
    validate_in("US", draft)
}

fn code(country: &str) -> CountryCode {
    CountryCode::parse(country).unwrap()
}

fn codes(issues: &[FieldIssue]) -> Vec<&'static str> {
    issues.iter().map(|issue| issue.code).collect()
}

#[test]
fn a_valid_candidate_is_trimmed_lowercased_and_defaults_to_en_us() {
    let valid = validate(CandidateDraft {
        phone: Some(" +5511987654321 ".to_owned()),
        country_code: Some("DE".to_owned()),
        ..draft("  Ana Souza ", " Ana.Souza@Example.COM ")
    })
    .unwrap();
    assert_eq!(valid.full_name, "Ana Souza");
    assert_eq!(valid.email.as_deref(), Some("ana.souza@example.com"));
    assert_eq!(valid.phone.as_deref(), Some("+5511987654321"));
    assert_eq!(valid.country, Some(code("DE")));
    assert_eq!(valid.locale, NoticeLocale::EnUs);
    let pt = validate(CandidateDraft {
        locale: Some("pt-BR".to_owned()),
        ..draft("Ana", "ana@example.com")
    })
    .unwrap();
    assert_eq!(pt.locale, NoticeLocale::PtBr);
}

#[test]
fn every_invalid_field_is_reported_with_its_code_and_never_its_value() {
    let issues = validate(CandidateDraft {
        full_name: "   ".to_owned(),
        email: Some("not an email".to_owned()),
        phone: Some("12ab34".to_owned()),
        country_code: Some("XX".to_owned()),
        locale: Some("fr-FR".to_owned()),
        ..draft("x", "x@example.com")
    })
    .unwrap_err();
    assert_eq!(
        codes(&issues),
        [
            "full_name.invalid_length",
            "email.invalid",
            "country_code.unknown",
            "phone.invalid_format",
            "locale.unsupported",
        ]
    );
    for issue in &issues {
        for value in ["not an email", "12ab34", "XX", "fr-FR"] {
            assert!(!issue.message.contains(value), "{issue:?}");
        }
    }
    let long = "a".repeat(MAX_FULL_NAME_CHARS + 1);
    assert_eq!(
        codes(&validate(draft(&long, "a@example.com")).unwrap_err()),
        ["full_name.invalid_length"]
    );
    assert!(validate(draft(&"é".repeat(MAX_FULL_NAME_CHARS), "a@example.com")).is_ok());
    assert_eq!(
        codes(&validate(draft("Ana\u{7}Souza", "a@example.com")).unwrap_err()),
        ["full_name.control_characters"]
    );
    // Lowercase country codes are not codes.
    assert_eq!(
        codes(
            &validate(CandidateDraft {
                country_code: Some("de".to_owned()),
                ..draft("Ana", "a@example.com")
            })
            .unwrap_err()
        ),
        ["country_code.unknown"]
    );
}

#[test]
fn e164_numbers() {
    for valid in ["+14155550123", "+5511987654321", "+12", "+123456789012345"] {
        assert!(is_e164(valid), "{valid}");
    }
    for invalid in [
        "14155550123",
        "+0123456",
        "+1",
        "+1234567890123456",
        "+1 415 555 0123",
        "+1-415",
        "",
        "+",
    ] {
        assert!(!is_e164(invalid), "{invalid}");
    }
}

#[test]
fn debug_output_never_shows_personal_data() {
    let draft = CandidateDraft {
        phone: Some("+5511987654321".to_owned()),
        ..draft("Ana Souza", "ana@example.com")
    };
    let valid = validate(draft.clone()).unwrap();
    for shown in [format!("{draft:?}"), format!("{valid:?}")] {
        for secret in ["Ana", "Souza", "ana@example.com", "5511987654321"] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
}

/// AC 3 (spec §6.3, §6.4): a US unit and an EU-resident candidate keep the record 365 days, the
/// US legal hold and the larger minimum; a candidate without a country follows the unit alone.
#[test]
fn a_us_unit_with_an_eu_resident_candidate_keeps_365_days() {
    let profile = effective_profile(code("US"), Some(code("DE")));
    assert_eq!(profile.pack.as_str(), "us");
    assert_eq!(profile.legal_hold_days, 365);
    assert_eq!(retention_days(&profile, None), 365);
    let last_activity: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
    assert_eq!(
        retention_until(last_activity, retention_days(&profile, None)),
        "2027-12-01T10:00:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(
        retention_days(&effective_profile(code("US"), None), None),
        365
    );
    assert_eq!(
        retention_days(&effective_profile(code("DE"), None), None),
        180
    );
    assert_eq!(
        retention_days(&effective_profile(code("BR"), Some(code("FR"))), None),
        180
    );
    // An EU unit with a US-resident candidate: the US hold and minimum apply too.
    assert_eq!(
        retention_days(&effective_profile(code("DE"), Some(code("US"))), None),
        365
    );
}

#[test]
fn a_candidate_country_of_the_units_own_pack_changes_nothing() {
    for (unit, candidate) in [("DE", "FR"), ("US", "US"), ("BR", "BR"), ("JP", "KE")] {
        assert_eq!(
            effective_profile(code(unit), Some(code(candidate))),
            CountryPackRegistry::privacy_profile(code(unit)),
            "{unit} {candidate}"
        );
    }
}

#[test]
fn retention_saturates_instead_of_overflowing() {
    assert_eq!(retention_until(Timestamp::MAX, 365), Timestamp::MAX);
}

#[test]
fn malformed_cursors_name_nothing() {
    for text in [
        "",
        "not base64!",
        "AAAA",
        &URL_SAFE_NO_PAD.encode("12:not-a-uuid"),
        &URL_SAFE_NO_PAD.encode(format!("x:{}", Uuid::nil())),
        &URL_SAFE_NO_PAD.encode(format!("{}:{}", i64::MAX, Uuid::nil())),
    ] {
        assert_eq!(ListCursor::decode(text), None, "{text}");
    }
}

fn country() -> impl Strategy<Value = CountryCode> {
    prop::sample::select(CountryCode::all().collect::<Vec<_>>())
}

fn timestamp() -> impl Strategy<Value = Timestamp> {
    // 1970 to 2200, to the microsecond.
    (0i64..7_258_118_400_000_000).prop_map(|micros| Timestamp::from_microsecond(micros).unwrap())
}

proptest! {
    /// Spec §6.3 and §6.4 for every pair of countries: the effective retention keeps the record
    /// at least as long as either pack's legal hold and either pack's minimum, never longer than
    /// the larger of the combined maximum and the hold, and the unit's pack always supplies the
    /// notices.
    #[test]
    fn retention_respects_both_packs_holds_and_minimums(
        unit in country(),
        candidate in prop::option::of(country()),
    ) {
        let profile = effective_profile(unit, candidate);
        let own = CountryPackRegistry::privacy_profile(unit);
        let days = retention_days(&profile, None);
        prop_assert_eq!(profile.pack, own.pack);
        let mut inputs = vec![own];
        inputs.extend(candidate.map(CountryPackRegistry::privacy_profile));
        for input in &inputs {
            prop_assert!(days >= input.legal_hold_days);
            prop_assert!(days >= input.retention.min_days());
        }
        prop_assert!(days <= profile.retention.max_days().max(profile.legal_hold_days));
        prop_assert!(profile.retention.min_days() <= profile.retention.default_days());
        prop_assert!(profile.retention.default_days() <= profile.retention.max_days());
    }

    /// Retention runs forward from the last activity: later activity never gives an earlier
    /// date, and the date lies exactly `days` days of 24 hours later.
    #[test]
    fn retention_is_monotonic_in_the_last_activity(
        a in timestamp(),
        b in timestamp(),
        days in 0u32..5000,
    ) {
        let (early, late) = if a <= b { (a, b) } else { (b, a) };
        prop_assert!(retention_until(early, days) <= retention_until(late, days));
        prop_assert_eq!(
            retention_until(a, days).as_microsecond() - a.as_microsecond(),
            i64::from(days) * 86_400_000_000
        );
    }

    /// Whatever the input, a valid candidate holds the stored form: a trimmed name of 1 to 200
    /// characters, a lowercased email, an E.164 phone; and validation never panics.
    #[test]
    fn valid_candidates_hold_the_stored_form(
        full_name in any::<String>(),
        email in prop_oneof![any::<String>(), "[A-Za-z0-9._]{1,20}@[A-Za-z0-9]{1,10}\\.[A-Za-z]{2,4}"],
        phone in prop::option::of(prop_oneof![any::<String>(), "\\+[0-9]{1,16}"]),
        country_code in prop::option::of("[A-Za-z]{2}"),
        locale in prop::option::of(prop_oneof![Just("en-US".to_owned()), Just("pt-BR".to_owned()), any::<String>()]),
    ) {
        let draft = CandidateDraft {
            email: Some(email),
            phone,
            country_code,
            locale,
            ..draft(&full_name, "x@example.com")
        };
        if let Ok(valid) = validate(draft) {
            prop_assert_eq!(valid.full_name.trim(), valid.full_name.as_str());
            prop_assert!((1..=MAX_FULL_NAME_CHARS).contains(&valid.full_name.chars().count()));
            prop_assert!(valid.email.iter().all(|email| email.to_lowercase() == *email));
            prop_assert!(valid.phone.as_deref().is_none_or(is_e164));
            prop_assert!(valid.has_key());
        }
    }

    /// A cursor survives the round trip, and decoding arbitrary text never panics.
    #[test]
    fn cursors_round_trip(at in timestamp(), id in any::<u128>(), text in any::<String>()) {
        let cursor = ListCursor {
            created_at: at,
            id: CandidateId::from_uuid(Uuid::from_u128(id)),
        };
        prop_assert_eq!(ListCursor::decode(&cursor.encode()), Some(cursor));
        let _ = ListCursor::decode(&text);
    }
}
