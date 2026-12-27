use super::*;
use crate::imports::test_support::{COLUMNS, country, job, mapping, stage};

fn codes(mapping: &Mapping, unit: &str, jobs: &[JobTarget]) -> Vec<&'static str> {
    let context = MappingContext {
        unit_country: country(unit),
        column_count: COLUMNS.len(),
        jobs,
    };
    check_mapping(mapping, &context)
        .into_iter()
        .map(|issue| issue.code)
        .collect()
}

fn only(targets: &[Target]) -> Mapping {
    Mapping {
        fields: targets.iter().copied().zip(0..).collect(),
        ..Mapping::default()
    }
}

#[test]
fn a_complete_mapping_breaks_no_rule() {
    assert!(codes(&mapping(), "BR", &[]).is_empty());
}

#[test]
fn each_identity_key_alone_is_enough() {
    for key in [
        Target::Email,
        Target::Phone,
        Target::TaxId,
        Target::LinkedinUrl,
    ] {
        assert!(codes(&only(&[Target::FullName, key]), "BR", &[]).is_empty());
    }
}

#[test]
fn a_mapping_without_an_identity_key_is_refused() {
    let found = codes(&only(&[Target::FullName]), "BR", &[]);
    assert_eq!(found, ["mapping.identity_key_required"]);
}

#[test]
fn a_mapping_without_a_name_is_refused() {
    let found = codes(&only(&[Target::Email]), "BR", &[]);
    assert_eq!(found, ["mapping.name_required"]);
}

#[test]
fn one_part_of_a_name_is_enough_and_both_forms_conflict() {
    assert!(codes(&only(&[Target::LastName, Target::Email]), "BR", &[]).is_empty());
    let both = only(&[Target::FullName, Target::FirstName, Target::Email]);
    assert_eq!(codes(&both, "BR", &[]), ["mapping.name_conflict"]);
}

#[test]
fn a_stage_needs_a_job() {
    let stage = only(&[Target::FullName, Target::Email, Target::Stage]);
    assert_eq!(codes(&stage, "BR", &[]), ["mapping.stage_without_job"]);
}

#[test]
fn a_tax_id_needs_a_person_kind_or_a_country_column() {
    let tax = [Target::FullName, Target::TaxId];
    // Antarctica has no person tax ID kind.
    assert_eq!(
        codes(&only(&tax), "AQ", &[]),
        ["mapping.tax_id_unsupported"]
    );
    let with_country = only(&[Target::FullName, Target::TaxId, Target::CountryCode]);
    assert!(codes(&with_country, "AQ", &[]).is_empty());
    let mut defaulted = only(&tax);
    defaulted.defaults.country_code = Some("bra".into());
    assert!(codes(&defaulted, "AQ", &[]).is_empty());
}

#[test]
fn a_column_serves_one_target() {
    let mut reused = only(&[Target::FullName, Target::Email]);
    reused.fields.insert(Target::Email, 0);
    assert_eq!(codes(&reused, "BR", &[]), ["mapping.column_reused"]);
}

#[test]
fn a_column_must_be_in_the_file() {
    let mut unknown = only(&[Target::FullName, Target::Email]);
    unknown.fields.insert(Target::Email, 10);
    assert_eq!(codes(&unknown, "BR", &[]), ["mapping.unknown_column"]);
}

#[test]
fn wrong_defaults_are_refused() {
    let mut wrong = mapping();
    wrong.defaults.country_code = Some("XX".into());
    wrong.defaults.locale = Some("fr-FR".into());
    assert_eq!(
        codes(&wrong, "BR", &[]),
        ["country_code.unknown", "locale.unsupported"]
    );
}

#[test]
fn jobs_and_stages_must_be_the_units_and_active() {
    let jobs = [job(false)];
    let mut known = mapping();
    known.values.job.insert("a".into(), Some(jobs[0].id));
    known.values.job.insert("b".into(), None);
    // A job that is not open may be mapped.
    assert!(codes(&known, "BR", &jobs).is_empty());

    let mut unknown_job = mapping();
    unknown_job
        .values
        .job
        .insert("a".into(), Some(JobId::new()));
    assert_eq!(codes(&unknown_job, "BR", &jobs), ["mapping.unknown_job"]);

    let stages = |stage_id| {
        let mut mapping = known.clone();
        let map = [("x".to_owned(), stage_id)].into();
        mapping.values.stage.insert(jobs[0].id, map);
        mapping
    };
    assert_eq!(
        codes(&stages(stage(true, false).id), "BR", &jobs),
        ["mapping.unknown_stage"]
    );
    assert_eq!(
        codes(&stages(jobs[0].stages[2].id), "BR", &jobs),
        ["mapping.stage_not_active"]
    );
}

#[test]
fn the_defaults_come_from_the_unit_and_its_pack() {
    for (unit, locale, date_format) in [
        ("BR", NoticeLocale::PtBr, DateFormat::DayMonthYear),
        ("US", NoticeLocale::EnUs, DateFormat::MonthDayYear),
        ("DE", NoticeLocale::EnUs, DateFormat::DayMonthYear),
        ("JP", NoticeLocale::EnUs, DateFormat::YearMonthDay),
    ] {
        let defaults = effective_defaults(&MappingDefaults::default(), country(unit));
        let expected = Defaults {
            country: country(unit),
            locale,
            date_format,
        };
        assert_eq!(defaults, expected);
    }
}
