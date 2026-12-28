use std::collections::BTreeMap;

use proptest::option;
use proptest::prelude::*;
use quick_xml::Reader;
use quick_xml::events::Event;

use super::*;
use crate::ids::JobId;
use crate::jobs::JobLanguage;
use crate::jobs::public::{
    PublicContractType, PublicJobSummary, PublicLocation, PublicRequirement,
};

const ORIGIN: &str = "https://jobs.example.test";

type Fields = BTreeMap<String, String>;

/// The `<source>` members and the members of each `<job>`, as a parser reads them.
fn parse(xml: &str) -> (Fields, Vec<Fields>) {
    let mut reader = Reader::from_str(xml);
    let mut path: Vec<String> = Vec::new();
    let (mut source, mut jobs) = (Fields::new(), Vec::<Fields>::new());
    let mut text = String::new();
    loop {
        match reader.read_event().expect("well-formed XML") {
            Event::Start(start) => {
                let name = start.name().as_ref().to_owned();
                if name == "job" {
                    jobs.push(Fields::new());
                }
                path.push(name);
                text.clear();
            }
            Event::Empty(empty) => {
                let name = empty.name().as_ref().to_owned();
                let fields = if path.len() == 2 {
                    jobs.last_mut().unwrap()
                } else {
                    &mut source
                };
                fields.insert(name, String::new());
            }
            Event::Text(part) => text.push_str(&part.xml10_content()),
            Event::GeneralRef(entity) => match entity.resolve_char_ref().unwrap() {
                Some(c) => text.push(c),
                None => text.push_str(
                    quick_xml::escape::resolve_predefined_entity(&entity.xml10_content())
                        .expect("a predefined entity"),
                ),
            },
            Event::End(_) => {
                let name = path.pop().unwrap();
                let value = std::mem::take(&mut text);
                match path.len() {
                    1 if name != "job" => {
                        source.insert(name, value);
                    }
                    2 => {
                        jobs.last_mut().unwrap().insert(name, value);
                    }
                    _ => {}
                }
            }
            Event::CData(_) => panic!("the feed never wraps text in CDATA"),
            Event::Eof => break,
            _ => {}
        }
    }
    (source, jobs)
}

fn any_text() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<String>(),
        r#"(<|>|&|"|'|\]\]>|<!\[CDATA\[|</job>|\r\n|\r|\x00|\x0B| |a|é){0,12}"#,
    ]
}

fn amount() -> impl Strategy<Value = i64> {
    prop_oneof![Just(0), Just(1), Just(i64::MAX), 0..=i64::MAX]
}

fn job() -> impl Strategy<Value = PublicJob> {
    let location = (any_text(), option::of(any_text()), option::of(any_text()));
    let salary = (
        amount(),
        amount(),
        // One currency of each exponent.
        prop_oneof![Just("USD"), Just("JPY"), Just("KWD")],
    );
    (
        any::<u128>(),
        any_text(),
        any_text(),
        any_text(),
        location,
        option::of(any_text()),
        option::of(salary),
        option::of(any_text()),
        any::<bool>(),
        prop::collection::vec((any_text(), any_text(), any::<bool>()), 0..3),
        option::of(any_text()),
    )
        .prop_map(
            |(
                id,
                title,
                company,
                description,
                location,
                contract,
                salary,
                department,
                remote,
                requirements,
                postal_code,
            )| {
                PublicJob {
                    form_revision: String::new(),
                    summary: PublicJobSummary {
                        id: JobId::from_uuid(uuid::Uuid::from_u128(id)),
                        title,
                        language: JobLanguage::parse("en-US").unwrap(),
                        business_unit_display_name: company,
                        location: PublicLocation {
                            country_code: location.0,
                            subdivision_code: location.1,
                            city: location.2,
                        },
                        workplace_type: WorkplaceType::parse(if remote {
                            "remote"
                        } else {
                            "hybrid"
                        })
                        .unwrap(),
                        contract_type: contract.map(|label| PublicContractType {
                            id: "full_time".to_owned(),
                            label,
                        }),
                        salary: salary.map(|(min, max, currency)| PublicSalary {
                            min_minor_units: min,
                            max_minor_units: max,
                            currency: currency.to_owned(),
                            period: SalaryPeriod::Month,
                        }),
                        department,
                        career_site_slug: None,
                        opened_at: "2026-12-10T12:00:00Z".parse().unwrap(),
                    },
                    organization_slug: "northstar".to_owned(),
                    logo_url: None,
                    postal_code,
                    valid_through: None,
                    website_url: None,
                    description,
                    requirements: requirements
                        .into_iter()
                        .map(|(name, description, must_have)| PublicRequirement {
                            name,
                            description,
                            must_have,
                        })
                        .collect(),
                }
            },
        )
}

fn feed(publisher: &str, jobs: &[PublicJob]) -> String {
    let built_at = "2026-12-23T08:30:00Z".parse().unwrap();
    job_feed(publisher, "northstar", ORIGIN, built_at, jobs)
}

#[test]
fn the_source_names_the_publisher_and_the_build_time() {
    let (source, jobs) = parse(&feed("Northstar & Co", &[]));
    assert!(jobs.is_empty());
    assert_eq!(source["publisher"], "Northstar & Co");
    assert_eq!(
        source["publisherurl"],
        format!("{ORIGIN}/careers/northstar")
    );
    assert_eq!(source["lastBuildDate"], "Wed, 23 Dec 2026 08:30:00 GMT");
}

proptest! {
    #[test]
    fn every_field_reads_back_as_the_jobs_field(
        publisher in any_text(),
        jobs in prop::collection::vec(job(), 0..4),
    ) {
        let (source, read) = parse(&feed(&publisher, &jobs));
        prop_assert_eq!(&source["publisher"], &xml_text(&publisher));
        prop_assert_eq!(read.len(), jobs.len());
        for (job, fields) in jobs.iter().zip(&read) {
            let summary = &job.summary;
            let id = summary.id.as_uuid().to_string();
            let optional = |value: Option<&String>| xml_text(value.map_or("", String::as_str));
            prop_assert_eq!(&fields["title"], &xml_text(&summary.title));
            prop_assert_eq!(&fields["date"], "Thu, 10 Dec 2026 12:00:00 GMT");
            prop_assert_eq!(&fields["referencenumber"], &id);
            prop_assert_eq!(
                &fields["url"],
                &format!("{ORIGIN}/careers/northstar/jobs/{id}?utm_source=job_feed")
            );
            prop_assert_eq!(&fields["company"], &xml_text(&summary.business_unit_display_name));
            prop_assert_eq!(&fields["city"], &optional(summary.location.city.as_ref()));
            prop_assert_eq!(
                &fields["state"],
                &optional(summary.location.subdivision_code.as_ref())
            );
            prop_assert_eq!(&fields["country"], &xml_text(&summary.location.country_code));
            prop_assert_eq!(&fields["postalcode"], &optional(job.postal_code.as_ref()));
            prop_assert_eq!(&fields["description"], &job_body_html(job));
            prop_assert_eq!(
                &fields["salary"],
                &summary.salary.as_ref().and_then(salary_text).unwrap_or_default()
            );
            prop_assert_eq!(
                &fields["jobtype"],
                &optional(summary.contract_type.as_ref().map(|kind| &kind.label))
            );
            prop_assert_eq!(&fields["category"], &optional(summary.department.as_ref()));
            prop_assert_eq!(
                fields.get("remotetype").is_some(),
                summary.workplace_type == WorkplaceType::Remote
            );
        }
    }
}

#[test]
fn a_salary_is_written_in_major_units_with_its_currency_and_period() {
    let salary = PublicSalary {
        min_minor_units: 1_000_005,
        max_minor_units: 2_000_000,
        currency: "USD".to_owned(),
        period: SalaryPeriod::Year,
    };
    assert_eq!(
        salary_text(&salary).as_deref(),
        Some("10000.05 - 20000.00 USD per year")
    );
}
