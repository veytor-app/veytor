use jiff::Timestamp;
use proptest::prelude::*;
use uuid::Uuid;

use super::*;
use crate::imports::test_support::{Setup, country, digest};

type Row<'a> = &'a [(Target, &'a str)];

const NAME: (Target, &str) = (Target::FullName, "Ana Souza");
const EMAIL: (Target, &str) = (Target::Email, "ana@example.com");
const PHONE: (Target, &str) = (Target::Phone, "+5511987654321");
const CPF: (Target, &str) = (Target::TaxId, "529.982.247-25");
const JOB: (Target, &str) = (Target::Job, "Engineer");

fn stored(id: u128) -> ExistingCandidate {
    ExistingCandidate {
        id: CandidateId::from_uuid(Uuid::from_u128(id)),
        full_name: "Ana Souza".into(),
        email: None,
        phone: None,
        linkedin_url: None,
        tax_id: None,
        country: None,
        locale: NoticeLocale::PtBr,
        notice: None,
        deferred_notice_due_at: None,
        applications: BTreeMap::new(),
    }
}

fn with_email(id: u128) -> ExistingCandidate {
    ExistingCandidate {
        email: Some("ana@example.com".into()),
        ..stored(id)
    }
}

fn existing(candidates: Vec<ExistingCandidate>) -> Existing {
    Existing {
        candidates,
        applied: BTreeMap::new(),
    }
}

fn run(setup: &Setup, existing: &Existing, rows: &[&[(Target, &str)]]) -> Vec<RowPlan> {
    let rows: Vec<CheckedRow> = rows
        .iter()
        .zip(2..)
        .map(|(values, line)| setup.row(line, values))
        .collect();
    plan(&rows, existing, &setup.rules())
}

fn codes(plan: &RowPlan) -> Vec<&'static str> {
    plan.errors
        .iter()
        .map(|error| error.code.as_str())
        .collect()
}

fn warnings(plan: &RowPlan) -> Vec<&'static str> {
    plan.warnings.iter().map(|w| w.code.as_str()).collect()
}

#[test]
fn an_applied_line_is_skipped_and_a_phone_refusal_repeats() {
    let setup = Setup::new();
    let holder = stored(7).id;
    let mut data = existing(Vec::new());
    data.applied.insert(2, EarlierLine::Applied);
    data.applied.insert(
        3,
        EarlierLine::PhoneUnconfirmed {
            candidate_id: Some(holder),
            holder_line: None,
        },
    );
    // Rule 1 comes first: line 2 has no valid key and is still skipped.
    let plans = run(&setup, &data, &[&[NAME], &[NAME, EMAIL]]);
    assert_eq!(plans[0].skip_reason, Some(SkipReason::AlreadyImported));
    assert!(plans[0].errors.is_empty());
    assert_eq!(codes(&plans[1]), ["candidate.phone_match_unconfirmed"]);
    assert_eq!(plans[1].errors[0].candidate_id, Some(holder));
}

#[test]
fn row_errors_come_before_retention_and_the_destination() {
    let setup = Setup::new();
    let old = (Target::LastActivityOn, "01/01/2020");
    let unknown = (Target::Job, "Designer");
    let plans = run(
        &setup,
        &existing(Vec::new()),
        &[
            &[NAME, EMAIL, (Target::Locale, "xx"), old, unknown],
            &[NAME, EMAIL, old, unknown],
            &[NAME, EMAIL, unknown],
        ],
    );
    assert_eq!(codes(&plans[0]), ["locale.unsupported"]);
    assert_eq!(codes(&plans[1]), ["last_activity_on.past_retention"]);
    assert_eq!(codes(&plans[2]), ["job.unmapped_value"]);
}

#[test]
fn a_date_one_day_inside_the_period_is_planned_and_one_at_its_end_is_refused() {
    let mut setup = Setup::new();
    setup.now = "2027-01-10T00:00:00Z".parse().unwrap();
    setup.unit_retention_days = Some(365);
    let on = |setup: &Setup, date| {
        let row: &[_] = &[NAME, EMAIL, (Target::LastActivityOn, date)];
        run(setup, &existing(Vec::new()), &[row]).remove(0)
    };
    assert_eq!(on(&setup, "11/01/2026").action, RowAction::Create);
    assert_eq!(
        codes(&on(&setup, "10/01/2026")),
        ["last_activity_on.past_retention"]
    );
    // The date starts at midnight UTC: a second earlier its period has not ended.
    setup.now = "2027-01-09T23:59:59Z".parse().unwrap();
    assert_eq!(on(&setup, "10/01/2026").action, RowAction::Create);
    let none: &[_] = &[NAME, EMAIL];
    let plans = run(&setup, &existing(Vec::new()), &[none]);
    assert_eq!(plans[0].action, RowAction::Create);
}

#[test]
fn today_and_a_date_that_has_not_started_in_utc_were_active_at_the_import() {
    let now: Timestamp = "2027-01-10T10:00:00Z".parse().unwrap();
    let at = |date: &str| last_activity(date.parse().unwrap(), now);
    assert_eq!(at("2027-01-09").to_string(), "2027-01-09T00:00:00Z");
    assert_eq!(at("2027-01-10"), now);
    assert_eq!(at("2027-01-11"), now);
}

#[test]
fn a_joined_row_takes_the_retention_of_the_candidates_country() {
    let mut setup = Setup::new();
    setup.unit_retention_days = None;
    let days = |code: Option<&str>| retention_days_for(setup.unit_country, None)(code.map(country));
    // A country whose combined profile keeps data for another period than the unit's.
    let Some(other) = CountryCode::all().find(|c| days(Some(c.as_str())) != days(None)) else {
        panic!("no country changes the retention period");
    };
    let shorter = days(Some(other.as_str())).min(days(None));
    let longer = days(Some(other.as_str())).max(days(None));
    let date = setup
        .now
        .checked_sub(jiff::SignedDuration::from_hours(
            i64::from(shorter + longer) * 12,
        ))
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    setup.mapping.defaults.date_format = Some(crate::imports::model::DateFormat::YearMonthDay);
    let date = date.to_string();
    let candidate = ExistingCandidate {
        country: Some(other),
        ..with_email(1)
    };
    let row: &[_] = &[NAME, EMAIL, (Target::LastActivityOn, &date)];
    let joined = run(&setup, &existing(vec![candidate]), &[row]).remove(0);
    let alone = run(&setup, &existing(Vec::new()), &[row]).remove(0);
    let refused = |plan: &RowPlan| plan.action == RowAction::Error;
    assert_eq!(refused(&joined), days(Some(other.as_str())) < days(None));
    assert_eq!(refused(&alone), days(None) < days(Some(other.as_str())));
}

#[test]
fn a_row_without_a_holder_creates_and_later_rows_meet_it() {
    let setup = Setup::new();
    let plans = run(
        &setup,
        &existing(Vec::new()),
        &[&[NAME, EMAIL, JOB], &[NAME, EMAIL, PHONE, JOB]],
    );
    assert_eq!(plans[0].action, RowAction::Create);
    assert_eq!(plans[1].action, RowAction::Merge);
    assert_eq!(plans[1].target_line, Some(2));
    assert_eq!(plans[1].matched_on, [KeyName::Email]);
}

#[test]
fn two_holders_refuse_the_row_and_list_every_colliding_key() {
    let setup = Setup::new();
    let phone = ExistingCandidate {
        phone: Some(PHONE.1.into()),
        ..stored(2)
    };
    let data = existing(vec![with_email(1), phone]);
    let plans = run(&setup, &data, &[&[NAME, EMAIL, PHONE]]);
    assert_eq!(codes(&plans[0]), ["candidate.key_held"]);
    let conflicts: Vec<_> = plans[0].errors[0]
        .conflicts
        .iter()
        .map(|c| (c.key, c.candidate_id.unwrap().as_uuid().as_u128()))
        .collect();
    assert_eq!(conflicts, [(KeyName::Email, 1), (KeyName::Phone, 2)]);
}

#[test]
fn a_collision_names_a_holder_in_the_file_by_its_line() {
    let setup = Setup::new();
    let data = existing(vec![with_email(1)]);
    let other = (Target::Email, "other@example.com");
    let plans = run(
        &setup,
        &data,
        &[&[NAME, other, PHONE], &[NAME, EMAIL, PHONE]],
    );
    let conflicts: Vec<_> = plans[1].errors[0]
        .conflicts
        .iter()
        .map(|c| (c.key, c.candidate_id.is_some(), c.holder_line))
        .collect();
    assert_eq!(
        conflicts,
        [
            (KeyName::Email, true, None),
            (KeyName::Phone, false, Some(2))
        ]
    );
}

#[test]
fn a_phone_alone_never_joins() {
    let setup = Setup::new();
    let holder = ExistingCandidate {
        phone: Some(PHONE.1.into()),
        ..stored(2)
    };
    let data = existing(vec![holder.clone()]);
    let other: (Target, &str) = (Target::Phone, "+5511912345678");
    let plans = run(
        &setup,
        &data,
        &[&[NAME, PHONE, EMAIL], &[NAME, other], &[NAME, other]],
    );
    assert_eq!(codes(&plans[0]), ["candidate.phone_match_unconfirmed"]);
    assert_eq!(plans[0].errors[0].candidate_id, Some(holder.id));
    assert_eq!(codes(&plans[2]), ["candidate.phone_match_unconfirmed"]);
    assert_eq!(plans[2].errors[0].candidate_id, None);
    assert_eq!(plans[2].errors[0].holder_line, Some(3));
    assert_eq!(plans[2].target_line, None);
}

#[test]
fn a_merge_adds_what_is_missing_and_warns_about_what_differs() {
    let setup = Setup::new();
    let candidate = ExistingCandidate {
        full_name: "Ana Lima".into(),
        phone: Some("+5511900000000".into()),
        country: Some(country("PT")),
        locale: NoticeLocale::EnUs,
        ..with_email(1)
    };
    let id = candidate.id;
    let row: &[_] = &[
        NAME,
        EMAIL,
        PHONE,
        CPF,
        (Target::CountryCode, "BR"),
        (Target::Locale, "pt-BR"),
    ];
    let plans = run(&setup, &existing(vec![candidate]), &[row]);
    assert_eq!(plans[0].action, RowAction::Merge);
    assert_eq!(plans[0].target_candidate_id, Some(id));
    assert_eq!(
        warnings(&plans[0]),
        [
            "full_name_differs",
            "phone_differs",
            "country_code_differs",
            "locale_differs"
        ]
    );
}

#[test]
fn a_differing_key_of_each_kind_warns_and_an_empty_locale_does_not() {
    let setup = Setup::new();
    let linkedin = "https://www.linkedin.com/in/ana-souza";
    let candidate = ExistingCandidate {
        linkedin_url: Some(linkedin.into()),
        tax_id: Some(RowTaxId {
            kind: "cpf".into(),
            digest: "00".into(),
        }),
        email: Some("old@example.com".into()),
        locale: NoticeLocale::EnUs,
        ..stored(1)
    };
    let url = (Target::LinkedinUrl, linkedin);
    let plans = run(
        &setup,
        &existing(vec![candidate]),
        &[&[NAME, url, EMAIL, CPF]],
    );
    assert_eq!(plans[0].skip_reason, Some(SkipReason::NoChange));
    assert_eq!(warnings(&plans[0]), ["email_differs", "tax_id_differs"]);
}

#[test]
fn an_application_is_written_once_and_another_stage_warns() {
    let setup = Setup::new();
    let interview = (Target::Stage, "Interview");
    let plans = run(
        &setup,
        &existing(vec![with_email(1)]),
        &[&[NAME, EMAIL, JOB], &[NAME, EMAIL, JOB, interview]],
    );
    assert_eq!(plans[0].action, RowAction::Merge);
    assert_eq!(plans[1].skip_reason, Some(SkipReason::AlreadyImported));
    assert_eq!(warnings(&plans[1]), ["stage_differs"]);
}

fn owed(id: u128, notice: NoticeStatus) -> ExistingCandidate {
    ExistingCandidate {
        tax_id: Some(RowTaxId {
            kind: "cpf".into(),
            digest: hex::encode(digest("cpf", "52998224725").as_bytes()),
        }),
        notice: Some(notice),
        ..stored(id)
    }
}

fn counts(setup: &Setup, data: &Existing, rows: &[&[(Target, &str)]]) -> PreviewSummary {
    summarize(&run(setup, data, rows), data, &setup.rules())
}

fn notices(email: u64, phone: u64, undelivered: u64) -> NoticeCounts {
    NoticeCounts {
        email,
        phone,
        undelivered,
    }
}

#[test]
fn a_new_candidate_is_counted_once_by_its_final_channel() {
    let mut setup = Setup::new();
    let none = existing(Vec::new());
    let cases: [(Row<'_>, bool, NoticeCounts); 4] = [
        (&[NAME, EMAIL, PHONE], true, notices(1, 0, 0)),
        (&[NAME, PHONE], true, notices(0, 1, 0)),
        (&[NAME, PHONE], false, notices(0, 0, 1)),
        (&[NAME, CPF], true, notices(0, 0, 1)),
    ];
    for (row, code_channel, expected) in cases {
        setup.code_channel = code_channel;
        assert_eq!(counts(&setup, &none, &[row]).notices, expected);
    }
}

#[test]
fn a_later_row_that_adds_a_key_changes_a_new_candidates_channel() {
    let setup = Setup::new();
    let summary = counts(
        &setup,
        &existing(Vec::new()),
        &[&[NAME, CPF], &[NAME, CPF, EMAIL]],
    );
    assert_eq!(summary.notices, notices(1, 0, 0));
    assert_eq!(summary.candidates_to_create, 1);
    assert_eq!(summary.keys_to_add, 1);
    assert_eq!(summary.key_change_notices, 1);
}

#[test]
fn a_merge_that_adds_a_key_delivers_an_owed_notice() {
    let mut setup = Setup::new();
    let row: &[_] = &[NAME, CPF, EMAIL, PHONE];
    for status in [
        NoticeStatus::Pending,
        NoticeStatus::Ambiguous,
        NoticeStatus::Undelivered,
    ] {
        let data = existing(vec![owed(1, status)]);
        assert_eq!(counts(&setup, &data, &[row]).notices, notices(1, 0, 0));
    }
    for status in [NoticeStatus::Sent, NoticeStatus::Recorded] {
        let data = existing(vec![owed(1, status)]);
        assert_eq!(counts(&setup, &data, &[row]).notices, notices(0, 0, 0));
    }
    let data = existing(vec![owed(1, NoticeStatus::Undelivered)]);
    let phone: &[_] = &[NAME, CPF, PHONE];
    assert_eq!(counts(&setup, &data, &[phone]).notices, notices(0, 0, 0));
    setup.code_channel = true;
    assert_eq!(counts(&setup, &data, &[phone]).notices, notices(0, 1, 0));
}

#[test]
fn a_deferred_notice_is_caused_only_after_its_backstop_ended() {
    let setup = Setup::new();
    let row: &[_] = &[NAME, CPF, EMAIL];
    let later = setup
        .now
        .checked_add(jiff::SignedDuration::from_hours(1))
        .unwrap();
    for (status, due, expected) in [
        (NoticeStatus::Pending, later, 0),
        (NoticeStatus::Undelivered, later, 1),
        (NoticeStatus::Undelivered, setup.now, 0),
    ] {
        let candidate = ExistingCandidate {
            deferred_notice_due_at: Some(due),
            ..owed(1, status)
        };
        let summary = counts(&setup, &existing(vec![candidate]), &[row]);
        assert_eq!(summary.notices.email, expected);
    }
}

#[test]
fn the_summary_counts_rows_applications_and_codes() {
    let setup = Setup::new();
    let summary = counts(
        &setup,
        &existing(Vec::new()),
        &[
            &[NAME, EMAIL, JOB],
            &[NAME, EMAIL, JOB, (Target::Stage, "Interview")],
            &[NAME],
        ],
    );
    assert_eq!(
        (summary.rows, summary.create, summary.skip, summary.error),
        (3, 1, 1, 1)
    );
    assert_eq!(summary.applications_to_create, 1);
    assert_eq!(summary.with_warnings, 1);
    assert_eq!(summary.by_skip_reason[&SkipReason::AlreadyImported], 1);
    assert_eq!(summary.by_error_code[&RowErrorCode::IdentityRequired], 1);
    assert_eq!(summary.by_warning_code[&RowWarningCode::StageDiffers], 1);
}

/// A few values of each key, so that rows of a file often meet each other and the stored ones.
fn file_row() -> impl Strategy<Value = Vec<(Target, &'static str)>> {
    let pick = |target, values: [&'static str; 2]| {
        prop::option::of(prop::sample::select(values.to_vec()))
            .prop_map(move |value| value.map(|value| (target, value)))
    };
    (
        pick(Target::Email, ["a@example.com", "b@example.com"]),
        pick(Target::Phone, ["+5511911111111", "+5511922222222"]),
        pick(Target::TaxId, ["529.982.247-25", "111.444.777-35"]),
        pick(
            Target::LinkedinUrl,
            [
                "https://www.linkedin.com/in/aaa",
                "https://www.linkedin.com/in/bbb",
            ],
        ),
        pick(Target::Job, ["Engineer", "Designer"]),
        pick(Target::Stage, ["Applied", "Interview"]),
    )
        .prop_map(|(a, b, c, d, e, f)| {
            [Some(NAME), a, b, c, d, e, f]
                .into_iter()
                .flatten()
                .collect()
        })
}

/// Stored candidates that share no key, as the unique indexes keep them.
fn stored_candidates() -> impl Strategy<Value = Vec<ExistingCandidate>> {
    (any::<[bool; 4]>()).prop_map(|[a, b, c, d]| {
        let mut candidates = Vec::new();
        if a || b {
            candidates.push(ExistingCandidate {
                email: a.then(|| "a@example.com".into()),
                phone: b.then(|| "+5511911111111".into()),
                ..stored(1)
            });
        }
        if c || d {
            candidates.push(ExistingCandidate {
                email: c.then(|| "b@example.com".into()),
                phone: d.then(|| "+5511922222222".into()),
                ..stored(2)
            });
        }
        candidates
    })
}

/// The stored data after the commit of `plans`.
fn applied(data: &Existing, plans: &[RowPlan]) -> Existing {
    let mut book = Book::new(data);
    let mut next = data.clone();
    for plan in plans {
        book.apply(plan);
        match plan.action {
            RowAction::Error => {
                if let Some(error) = plan
                    .errors
                    .iter()
                    .find(|e| e.code == RowErrorCode::PhoneMatchUnconfirmed)
                {
                    let refusal = EarlierLine::PhoneUnconfirmed {
                        candidate_id: error.candidate_id,
                        holder_line: error.holder_line,
                    };
                    next.applied.insert(plan.line, refusal);
                }
            }
            _ => {
                next.applied.insert(plan.line, EarlierLine::Applied);
            }
        }
    }
    next.candidates = book
        .people
        .iter()
        .enumerate()
        .map(|(index, person)| {
            let tax_id = person.keys.get(&KeyName::TaxId).map(|key| {
                let (kind, digest) = key.split_once(':').unwrap();
                RowTaxId {
                    kind: kind.into(),
                    digest: digest.into(),
                }
            });
            ExistingCandidate {
                email: person.keys.get(&KeyName::Email).cloned(),
                phone: person.keys.get(&KeyName::Phone).cloned(),
                linkedin_url: person.keys.get(&KeyName::LinkedinUrl).cloned(),
                tax_id,
                country: person.country,
                applications: person.applications.clone(),
                ..stored(index as u128 + 100)
            }
        })
        .collect();
    next
}

proptest! {
    #[test]
    fn the_plan_keeps_the_properties_of_the_spec(
        rows in prop::collection::vec(file_row(), 0..8),
        candidates in stored_candidates(),
    ) {
        let setup = Setup::new();
        let rows: Vec<CheckedRow> = rows
            .iter()
            .zip(2..)
            .map(|(values, line)| setup.row(line, values))
            .collect();
        let data = existing(candidates.clone());
        let plans = plan(&rows, &data, &setup.rules());

        // Deterministic, and independent of the order of the stored candidates.
        let reversed = existing(candidates.into_iter().rev().collect());
        prop_assert_eq!(&plans, &plan(&rows, &reversed, &setup.rules()));

        // Replayed row by row: a create takes no held key, a merge has exactly one holder
        // through a key that is not the phone, and a collision names every held key.
        let mut book = Book::new(&data);
        for plan in &plans {
            let held: Vec<(KeyName, usize)> = keys_of(&plan.values)
                .into_iter()
                .filter_map(|(name, value)| Some((name, book.holder_of(name, &value)?)))
                .collect();
            let holders: BTreeSet<usize> = held.iter().map(|(_, i)| *i).collect();
            match plan.action {
                RowAction::Create => prop_assert!(held.is_empty()),
                RowAction::Merge => {
                    prop_assert_eq!(holders.len(), 1);
                    prop_assert!(held.iter().any(|(name, _)| *name != KeyName::Phone));
                }
                _ => {}
            }
            for error in plan.errors.iter().filter(|e| e.code == RowErrorCode::KeyHeld) {
                prop_assert!(holders.len() > 1);
                prop_assert_eq!(error.conflicts.len(), held.len());
                for conflict in &error.conflicts {
                    prop_assert!(conflict.candidate_id.is_some() != conflict.holder_line.is_some());
                }
            }
            book.apply(plan);
        }

        let again = plan(&rows, &applied(&data, &plans), &setup.rules());
        prop_assert!(again.iter().all(|p| !matches!(p.action, RowAction::Create | RowAction::Merge)));
    }
}
