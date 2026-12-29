use jiff::Timestamp;
use proptest::option;
use proptest::prelude::*;
use serde_json::Value;

use super::*;
use crate::ids::JobId;
use crate::jobs::JobLanguage;
use crate::jobs::public::{
    PublicContractType, PublicJobSummary, PublicLocation, PublicRequirement,
};

const ORIGIN: &str = "https://jobs.example.test";

fn job() -> PublicJob {
    PublicJob {
        form_revision: "revision".to_owned(),
        summary: PublicJobSummary {
            id: JobId::from_uuid(uuid::Uuid::from_u128(1)),
            title: "Backend Engineer".to_owned(),
            language: JobLanguage::parse("en-US").unwrap(),
            business_unit_display_name: "Northstar".to_owned(),
            location: PublicLocation {
                country_code: "US".to_owned(),
                subdivision_code: Some("US-TX".to_owned()),
                city: Some("Austin".to_owned()),
            },
            workplace_type: WorkplaceType::parse("onsite").unwrap(),
            contract_type: Some(PublicContractType {
                id: "full_time".to_owned(),
                label: "Full-time employee".to_owned(),
            }),
            salary: Some(PublicSalary {
                min_minor_units: 9_000_000,
                max_minor_units: 12_000_005,
                currency: "USD".to_owned(),
                period: SalaryPeriod::Year,
            }),
            department: None,
            career_site_slug: None,
            opened_at: "2026-01-01T09:00:00Z".parse().unwrap(),
        },
        organization_slug: "northstar".to_owned(),
        logo_url: None,
        postal_code: None,
        valid_through: None,
        website_url: None,
        description: "Build services.\nRun them.\n\n- Rust\n- SQL".to_owned(),
        requirements: Vec::new(),
    }
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// The posting of a job that is still offered.
fn posting(job: &PublicJob) -> Value {
    job_posting(job, ORIGIN, at("2026-02-01T00:00:00Z")).expect("the job has a posting")
}

#[test]
fn an_onsite_job_has_the_members_of_the_spec() {
    let id = "00000000-0000-0000-0000-000000000001";
    assert_eq!(
        posting(&job()),
        json!({
            "@context": "https://schema.org/",
            "@type": "JobPosting",
            "title": "Backend Engineer",
            "description": "<p>Build services.<br>Run them.</p><ul><li>Rust</li><li>SQL</li></ul>",
            "datePosted": "2026-01-01T09:00:00Z",
            "employmentType": "FULL_TIME",
            "hiringOrganization": { "@type": "Organization", "name": "Northstar" },
            "jobLocation": { "@type": "Place", "address": {
                "@type": "PostalAddress",
                "addressLocality": "Austin",
                "addressRegion": "US-TX",
                "addressCountry": "US",
            } },
            "baseSalary": {
                "@type": "MonetaryAmount",
                "currency": "USD",
                "value": {
                    "@type": "QuantitativeValue",
                    "minValue": "90000.00",
                    "maxValue": "120000.05",
                    "unitText": "YEAR",
                },
            },
            "identifier": { "@type": "PropertyValue", "name": "Northstar", "value": id },
            "directApply": true,
            "url": format!("{ORIGIN}/careers/northstar/jobs/{id}"),
        })
    );
}

#[test]
fn a_remote_job_names_the_country_of_its_applicants_instead_of_a_place() {
    let mut job = job();
    job.summary.workplace_type = WorkplaceType::parse("remote").unwrap();
    job.summary.salary = None;
    job.summary.contract_type = None;
    job.logo_url = Some("https://cdn.example.test/logo.png".to_owned());
    let posting = posting(&job);
    assert_eq!(posting["jobLocationType"], "TELECOMMUTE");
    assert_eq!(
        posting["applicantLocationRequirements"],
        json!({ "@type": "Country", "name": "United States" })
    );
    assert_eq!(
        posting["hiringOrganization"]["logo"],
        "https://cdn.example.test/logo.png"
    );
    for absent in ["jobLocation", "baseSalary", "employmentType"] {
        assert!(posting.get(absent).is_none(), "{absent}");
    }
}

#[test]
fn every_contract_type_of_every_pack_has_an_employment_type() {
    let known = [
        "FULL_TIME",
        "PART_TIME",
        "CONTRACTOR",
        "TEMPORARY",
        "INTERN",
        "OTHER",
    ];
    for country in CountryCode::all() {
        for kind in CountryPackRegistry::contract_types(country) {
            let mut job = job();
            job.summary.location.country_code = country.as_str().to_owned();
            job.summary.contract_type = Some(PublicContractType {
                id: kind.id.to_owned(),
                label: kind.label.to_owned(),
            });
            let posting = posting(&job);
            let mapped = posting["employmentType"].as_str();
            assert!(
                mapped.is_some_and(|value| known.contains(&value)),
                "{country} {}",
                kind.id
            );
        }
    }
}

#[test]
fn amounts_keep_the_decimal_places_of_the_currency() {
    assert_eq!(major_units(0, 2), "0.00");
    assert_eq!(major_units(5, 3), "0.005");
    assert_eq!(major_units(1500, 0), "1500");
    assert_eq!(major_units(i64::MAX, 4), "922337203685477.5807");
}

/// Text with the characters that matter to HTML, XML, and `script` elements.
fn text() -> impl Strategy<Value = String> {
    let part = prop_oneof![
        any::<char>().prop_map(String::from),
        Just("</script>".to_owned()),
        Just("<!--".to_owned()),
        Just("]]>".to_owned()),
        Just("&amp;".to_owned()),
        Just("\"'<>&".to_owned()),
        Just("\u{0}\u{b}\u{fffe}".to_owned()),
        Just("\u{2028}\u{2029}".to_owned()),
        Just("\n\n- ".to_owned()),
        Just("\r\n".to_owned()),
    ];
    proptest::collection::vec(part, 0..24).prop_map(|parts| parts.concat())
}

/// The script-context escaping the job page applies (spec §7.7).
fn embedded(posting: &Value) -> String {
    serde_json::to_string(posting)
        .unwrap()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// The text of the description's HTML, with one line for each line of a block.
fn read_back(html: &str) -> Vec<String> {
    let mut text = html.to_owned();
    for tag in ["<br>", "</p>", "</li>"] {
        text = text.replace(tag, "\n");
    }
    for tag in ["<p>", "<ul>", "</ul>", "<li>"] {
        text = text.replace(tag, "");
    }
    assert!(!text.contains(['<', '>', '"', '\'']), "unescaped: {text:?}");
    let text = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    text.split_terminator('\n').map(str::to_owned).collect()
}

fn shown_lines(description: &str) -> Vec<String> {
    xml_text(description)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .filter(|line| {
            !line
                .chars()
                .all(|c| (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}')
        })
        .map(|line| line.strip_prefix("- ").unwrap_or(line).to_owned())
        .collect()
}

fn requirement(name: &str, description: &str, must_have: bool) -> PublicRequirement {
    PublicRequirement {
        name: name.to_owned(),
        description: description.to_owned(),
        must_have,
    }
}

#[test]
fn the_body_ends_with_the_requirements_as_the_job_page_shows_them() {
    let mut job = job();
    job.description = "Build services.".to_owned();
    job.requirements = vec![
        requirement("Rust", "Three years.\nIn production.", true),
        requirement("SQL", "", false),
    ];
    assert_eq!(
        job_body_html(&job),
        "<p>Build services.</p><h2>Requirements</h2><ul>\
         <li><strong>Rust</strong> (Must have)<br>Three years.<br>In production.</li>\
         <li><strong>SQL</strong></li></ul>"
    );
    assert_eq!(posting(&job)["description"], job_body_html(&job));
}

#[test]
fn the_requirement_texts_follow_the_language_of_the_job() {
    let mut job = job();
    job.summary.language = JobLanguage::parse("pt-BR").unwrap();
    job.requirements = vec![requirement("Rust", "", true)];
    assert!(
        job_body_html(&job)
            .ends_with("<h2>Requisitos</h2><ul><li><strong>Rust</strong> (Obrigatório)</li></ul>")
    );
}

#[test]
fn only_a_remote_job_is_telecommute() {
    let mut job = job();
    for workplace in ["onsite", "hybrid"] {
        job.summary.workplace_type = WorkplaceType::parse(workplace).unwrap();
        let posting = posting(&job);
        assert!(posting.get("jobLocationType").is_none(), "{workplace}");
        assert!(posting.get("applicantLocationRequirements").is_none());
    }
}

#[test]
fn the_posting_has_the_date_the_postal_code_and_the_website_when_the_job_does() {
    let mut job = job();
    let bare = posting(&job);
    assert!(bare.get("validThrough").is_none());
    assert!(bare["jobLocation"]["address"].get("postalCode").is_none());
    assert!(bare["hiringOrganization"].get("sameAs").is_none());

    job.valid_through = Some(at("2026-03-01T23:59:00Z"));
    job.postal_code = Some("78701".to_owned());
    job.website_url = Some("https://northstar.example/?a=1&b=</script>".to_owned());
    let full = posting(&job);
    assert_eq!(full["validThrough"], "2026-03-01T23:59:00Z");
    assert_eq!(full["jobLocation"]["address"]["postalCode"], "78701");
    assert_eq!(
        full["hiringOrganization"]["sameAs"],
        "https://northstar.example/?a=1&b=</script>"
    );
}

#[test]
fn a_job_has_no_posting_from_the_moment_its_date_passes() {
    let mut job = job();
    job.valid_through = Some(at("2026-03-01T12:00:00Z"));
    assert!(job_posting(&job, ORIGIN, at("2026-03-01T11:59:59.999999Z")).is_some());
    assert!(job_posting(&job, ORIGIN, at("2026-03-01T12:00:00Z")).is_none());
    assert!(job_posting(&job, ORIGIN, at("2027-01-01T00:00:00Z")).is_none());
}

#[test]
fn every_country_has_an_english_name() {
    for country in CountryCode::all() {
        let name = CountryPackRegistry::english_country_name(country);
        assert!(name.len() > 2, "{country}");
    }
    let brazil = CountryCode::parse("BR").unwrap();
    assert_eq!(CountryPackRegistry::english_country_name(brazil), "Brazil");
}

proptest! {
    #[test]
    fn a_requirement_never_adds_markup_to_the_body(
        name in text(),
        description in text(),
        must_have in any::<bool>(),
    ) {
        let mut job = job();
        job.description = String::new();
        job.requirements = vec![requirement(&name, &description, must_have)];
        let html = job_body_html(&job);
        let mut rest = html.clone();
        for tag in ["<h2>", "</h2>", "<ul>", "</ul>", "<li>", "</li>", "<strong>", "</strong>", "<br>"] {
            rest = rest.replace(tag, "");
        }
        prop_assert!(!rest.contains(['<', '>', '"', '\'']), "unescaped: {}", rest);
        let read = rest
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&amp;", "&");
        prop_assert!(read.contains(&xml_text(&name).replace(['\r', '\n'], "")) || name.contains(['\r', '\n']));
    }

    #[test]
    fn the_posting_reads_back_equal_and_never_leaves_its_script_element(
        title in text(),
        description in text(),
        name in text(),
        city in option::of(text()),
        postal_code in option::of(text()),
        website in option::of(text()),
        salary in option::of((0..=i64::MAX, 0..=i64::MAX, prop::sample::select(
            Currency::all().collect::<Vec<_>>()
        ))),
    ) {
        let mut job = job();
        job.summary.title = title.clone();
        job.summary.business_unit_display_name = name.clone();
        job.summary.location.city = city.clone();
        job.description = description.clone();
        job.postal_code = postal_code.clone();
        job.website_url = website.clone();
        job.summary.salary = salary.map(|(min, max, currency)| PublicSalary {
            min_minor_units: min,
            max_minor_units: max,
            currency: currency.as_str().to_owned(),
            period: SalaryPeriod::Month,
        });
        let posting = posting(&job);

        let embedded = embedded(&posting);
        let lower = embedded.to_lowercase();
        prop_assert!(!lower.contains("</script"));
        prop_assert!(!lower.contains("<!--"));
        let read: Value = serde_json::from_str(&embedded).unwrap();
        prop_assert_eq!(&read, &posting);

        prop_assert_eq!(read["title"].as_str().unwrap(), xml_text(&title));
        prop_assert_eq!(read["hiringOrganization"]["name"].as_str().unwrap(), xml_text(&name));
        prop_assert_eq!(
            read["jobLocation"]["address"]["addressLocality"].as_str().map(str::to_owned),
            city.as_deref().map(xml_text)
        );
        prop_assert_eq!(
            read["jobLocation"]["address"]["postalCode"].as_str().map(str::to_owned),
            postal_code.as_deref().map(xml_text)
        );
        prop_assert_eq!(read["hiringOrganization"]["sameAs"].as_str(), website.as_deref());
        prop_assert_eq!(
            read_back(read["description"].as_str().unwrap()),
            shown_lines(&description)
        );
        if let Some((min, max, currency)) = salary {
            let scale = currency.minor_unit_exponent();
            for (member, amount) in [("minValue", min), ("maxValue", max)] {
                let decimal = read["baseSalary"]["value"][member].as_str().unwrap();
                let places = decimal.split_once('.').map_or(0, |(_, places)| places.len());
                prop_assert_eq!(places, usize::from(scale));
                prop_assert_eq!(decimal.replace('.', "").parse::<i64>().unwrap(), amount);
            }
        }
    }
}
