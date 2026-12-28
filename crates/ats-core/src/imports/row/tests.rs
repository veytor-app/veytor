use super::*;
use crate::imports::model::DateFormat;
use crate::imports::test_support::{COLUMNS, Setup, job};

const NAME: (Target, &str) = (Target::FullName, "Ana Souza");
const EMAIL: (Target, &str) = (Target::Email, "ana@example.com");

fn codes(errors: &[RowError]) -> Vec<&'static str> {
    errors.iter().map(|error| error.code.as_str()).collect()
}

fn refusals(values: &[(Target, &str)]) -> Vec<&'static str> {
    codes(&Setup::new().row(2, values).errors)
}

#[test]
fn a_row_is_normalized_as_the_api_stores_it() {
    let row = Setup::new().row(
        2,
        &[
            (Target::FullName, "  Ana Souza  "),
            (Target::Email, " Ana@Example.com "),
            (Target::Phone, "(11) 98765-4321"),
            (Target::TaxId, "529.982.247-25"),
            (Target::LinkedinUrl, "http://br.linkedin.com/in/Ana-Souza/"),
            (Target::CountryCode, "bra"),
            (Target::Locale, "PT_br"),
            (Target::LastActivityOn, "05/01/2027"),
        ],
    );
    assert!(row.errors.is_empty(), "{:?}", row.errors);
    let values = row.values;
    assert_eq!(values.full_name.as_deref(), Some("Ana Souza"));
    assert_eq!(values.email.as_deref(), Some("ana@example.com"));
    assert_eq!(values.phone.as_deref(), Some("+5511987654321"));
    assert_eq!(values.tax_id.map(|tax| tax.kind).as_deref(), Some("cpf"));
    assert_eq!(
        values.linkedin_url.as_deref(),
        Some("https://www.linkedin.com/in/ana-souza")
    );
    assert_eq!(values.country_code.as_deref(), Some("BR"));
    assert_eq!(values.locale.as_deref(), Some("pt-BR"));
    assert_eq!(values.last_activity_on.as_deref(), Some("2027-01-05"));
    assert!(row.locale_given);
}

#[test]
fn an_empty_locale_takes_the_default_and_the_default_country_is_not_stored() {
    let row = Setup::new().row(2, &[NAME, EMAIL]);
    assert_eq!(row.values.locale.as_deref(), Some("pt-BR"));
    assert_eq!(row.values.country_code, None);
    assert!(!row.locale_given);
}

#[test]
fn first_and_last_names_are_joined_with_one_space() {
    let mut setup = Setup::new();
    setup.mapping.fields = [(Target::FirstName, 0), (Target::LastName, 1)].into();
    let cells = [Cell::Text(" Ana ".into()), Cell::Text("Souza".into())];
    let input = RowInput {
        line: 2,
        cells: &cells,
        cell_count_mismatch: false,
    };
    let row = validate_row(input, &setup.rules());
    assert_eq!(row.values.full_name.as_deref(), Some("Ana Souza"));
}

#[test]
fn each_broken_field_has_its_code() {
    let long = "a".repeat(201);
    for (values, code) in [
        (
            vec![EMAIL, (Target::FullName, " ")],
            "full_name.invalid_length",
        ),
        (
            vec![EMAIL, (Target::FullName, long.as_str())],
            "full_name.invalid_length",
        ),
        (
            vec![EMAIL, (Target::FullName, "A\u{7}na")],
            "full_name.control_characters",
        ),
        (
            vec![NAME, EMAIL, (Target::Phone, "abc")],
            "phone.invalid_format",
        ),
        (
            vec![
                NAME,
                EMAIL,
                (Target::LinkedinUrl, "https://example.com/ana"),
            ],
            "linkedin_url.invalid",
        ),
        (
            vec![NAME, EMAIL, (Target::CountryCode, "XXX")],
            "country_code.unknown",
        ),
        (
            vec![NAME, EMAIL, (Target::Locale, "es-ES")],
            "locale.unsupported",
        ),
        (
            vec![NAME, EMAIL, (Target::TaxId, "123")],
            "tax_id.invalid_format",
        ),
        (
            vec![NAME, EMAIL, (Target::TaxId, "529.982.247-26")],
            "tax_id.invalid_checksum",
        ),
        (
            vec![NAME, EMAIL, (Target::TaxId, "111.111.111-11")],
            "tax_id.invalid_value",
        ),
        (
            vec![
                NAME,
                EMAIL,
                (Target::CountryCode, "AQ"),
                (Target::TaxId, "123"),
            ],
            "tax_id.unsupported_kind",
        ),
        (
            vec![NAME, EMAIL, (Target::LastActivityOn, "2027-01-05")],
            "last_activity_on.invalid",
        ),
        (
            vec![NAME, EMAIL, (Target::LastActivityOn, "31/02/2026")],
            "last_activity_on.invalid",
        ),
        (
            vec![NAME, EMAIL, (Target::LastActivityOn, "12/01/2027")],
            "last_activity_on.in_future",
        ),
    ] {
        assert_eq!(refusals(&values), [code], "{values:?}");
    }
}

#[test]
fn a_row_needs_a_valid_identity_key() {
    assert_eq!(refusals(&[NAME]), ["candidate.identity_required"]);
    assert_eq!(
        refusals(&[NAME, (Target::Email, "ana")]),
        ["email.invalid", "candidate.identity_required"]
    );
    assert_eq!(
        refusals(&[NAME, EMAIL, (Target::Phone, "x")]),
        ["phone.invalid_format"]
    );
}

#[test]
fn a_date_is_in_the_future_only_after_the_latest_today_anywhere() {
    let mut setup = Setup::new();
    let row = |setup: &Setup, date| {
        let values = [NAME, EMAIL, (Target::LastActivityOn, date)];
        codes(&setup.row(2, &values).errors)
    };
    // At 09:59 UTC it is 23:59 of the same day at UTC+14.
    setup.now = "2027-01-10T09:59:00Z".parse().unwrap();
    assert!(row(&setup, "10/01/2027").is_empty());
    assert_eq!(row(&setup, "11/01/2027"), ["last_activity_on.in_future"]);
    setup.now = "2027-01-10T10:00:00Z".parse().unwrap();
    assert!(row(&setup, "11/01/2027").is_empty());
    assert_eq!(row(&setup, "12/01/2027"), ["last_activity_on.in_future"]);
}

#[test]
fn each_date_format_reads_its_own_order() {
    for (format, text) in [
        (DateFormat::YearMonthDay, "2026-03-04"),
        (DateFormat::DayMonthYear, "4/3/2026"),
        (DateFormat::MonthDayYear, "03/04/2026"),
    ] {
        let mut setup = Setup::new();
        setup.mapping.defaults.date_format = Some(format);
        let row = setup.row(2, &[NAME, EMAIL, (Target::LastActivityOn, text)]);
        assert_eq!(row.values.last_activity_on.as_deref(), Some("2026-03-04"));
    }
}

#[test]
fn a_record_with_an_array_is_refused() {
    let setup = Setup::new();
    let mut cells = vec![Cell::Empty; COLUMNS.len()];
    cells[0] = Cell::Text("Ana".into());
    cells[1] = Cell::Text("ana@example.com".into());
    cells[2] = Cell::Array;
    let input = RowInput {
        line: 2,
        cells: &cells,
        cell_count_mismatch: false,
    };
    let row = validate_row(input, &setup.rules());
    assert_eq!(codes(&row.errors), ["value.array_not_supported"]);
}

#[test]
fn a_record_with_a_wrong_cell_count_is_not_read() {
    let setup = Setup::new();
    // The cells are shifted, so any of them can hold the value of another column.
    let mut cells = vec![Cell::Text("529.982.247-25".into()); COLUMNS.len()];
    cells[2] = Cell::Array;
    let input = RowInput {
        line: 2,
        cells: &cells,
        cell_count_mismatch: true,
    };
    let row = validate_row(input, &setup.rules());
    assert_eq!(codes(&row.errors), ["row.cell_count"]);
    assert_eq!(row.values, RowValues::default());
    assert!(row.destination_errors.is_empty());
    assert!(!row.locale_given);
}

fn destination(setup: &Setup, job: &str, stage: &str) -> CheckedRow {
    let values = [NAME, EMAIL, (Target::Job, job), (Target::Stage, stage)];
    let values: Vec<_> = values.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    setup.row(2, &values)
}

#[test]
fn a_job_row_takes_the_mapped_or_the_first_active_stage() {
    let setup = Setup::new();
    let stages = &setup.jobs[0].stages;
    let first = destination(&setup, "Engineer", "");
    assert_eq!(first.values.job_id, Some(setup.jobs[0].id));
    assert_eq!(first.values.stage_id, Some(stages[0].id));
    let mapped = destination(&setup, " Engineer ", "Interview");
    assert_eq!(mapped.values.stage_id, Some(stages[1].id));
    let none = destination(&setup, "", "");
    assert!(none.destination_errors.is_empty());
    assert_eq!(none.values.job_id, None);
}

#[test]
fn each_destination_refusal_has_its_code() {
    let mut setup = Setup::new();
    let refused = |setup: &Setup, job, stage| {
        let row = destination(setup, job, stage);
        assert!(row.errors.is_empty());
        codes(&row.destination_errors)
    };
    assert_eq!(refused(&setup, "Designer", ""), ["job.unmapped_value"]);
    assert_eq!(
        refused(&setup, "Engineer", "Offer"),
        ["stage.unmapped_value"]
    );
    setup.jobs[0].stages[1].archived = true;
    assert_eq!(refused(&setup, "Engineer", "Interview"), ["stage.archived"]);
    setup.jobs[0].stages[1].archived = false;
    setup.jobs[0].stages[1].active = false;
    assert_eq!(
        refused(&setup, "Engineer", "Interview"),
        ["stage.not_active"]
    );
    let mut closed = job(false);
    closed.id = setup.jobs[0].id;
    setup.jobs = vec![closed];
    assert_eq!(refused(&setup, "Engineer", ""), ["job.not_open"]);
}
