//! What a public job looks like to job boards and search engines (career site spec §7.7): the
//! schema.org `JobPosting` of its page.

use std::sync::LazyLock;

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::country_packs::{CountryCode, CountryPackRegistry, Currency};
use crate::jobs::public::{PublicJob, PublicSalary};
use crate::jobs::{JobLanguage, SalaryPeriod, WorkplaceType};

/// Whether a job with this `valid_through` is still offered to search engines and job boards at
/// `now`. From that instant on, it has no `JobPosting` and is not in the XML feed, although it
/// stays `open` and its page stays up. The feed's query (`repo::job_public`) applies the same
/// rule before its limit.
pub fn is_offered(valid_through: Option<Timestamp>, now: Timestamp) -> bool {
    valid_through.is_none_or(|until| now < until)
}

/// The `JobPosting` JSON-LD of `job`, or `None` when it is no longer [offered](is_offered) at
/// `now`. `public_origin` is the configured origin of the public pages, without a trailing slash.
///
/// Every text of the job goes through [`xml_text`]. The result is JSON, not HTML: whoever writes
/// it into a `script` element escapes it for that context.
pub fn job_posting(job: &PublicJob, public_origin: &str, now: Timestamp) -> Option<Value> {
    if !is_offered(job.valid_through, now) {
        return None;
    }
    let summary = &job.summary;
    let id = summary.id.as_uuid().to_string();
    let display_name = xml_text(&summary.business_unit_display_name);

    let mut organization = object([
        ("@type", json!("Organization")),
        ("name", json!(display_name)),
    ]);
    if let Some(logo) = &job.logo_url {
        organization.insert("logo".to_owned(), json!(logo));
    }
    if let Some(website) = &job.website_url {
        organization.insert("sameAs".to_owned(), json!(website));
    }

    let mut posting = object([
        ("@context", json!("https://schema.org/")),
        ("@type", json!("JobPosting")),
        ("title", json!(xml_text(&summary.title))),
        ("description", json!(job_body_html(job))),
        ("datePosted", json!(summary.opened_at.to_string())),
        ("hiringOrganization", Value::Object(organization)),
        (
            "identifier",
            json!({ "@type": "PropertyValue", "name": display_name, "value": id }),
        ),
        ("directApply", json!(true)),
        (
            "url",
            json!(format!(
                "{public_origin}/careers/{}/jobs/{id}",
                job.organization_slug
            )),
        ),
    ]);

    let location = &summary.location;
    if summary.workplace_type == WorkplaceType::Remote {
        posting.insert("jobLocationType".to_owned(), json!("TELECOMMUTE"));
        posting.insert(
            "applicantLocationRequirements".to_owned(),
            json!({ "@type": "Country", "name": country_name(&location.country_code) }),
        );
    } else {
        let mut address = object([
            ("@type", json!("PostalAddress")),
            ("addressCountry", json!(location.country_code)),
        ]);
        if let Some(city) = &location.city {
            address.insert("addressLocality".to_owned(), json!(xml_text(city)));
        }
        if let Some(region) = &location.subdivision_code {
            address.insert("addressRegion".to_owned(), json!(region));
        }
        if let Some(postal_code) = &job.postal_code {
            address.insert("postalCode".to_owned(), json!(xml_text(postal_code)));
        }
        posting.insert(
            "jobLocation".to_owned(),
            json!({ "@type": "Place", "address": address }),
        );
    }

    let employment_type = summary.contract_type.as_ref().and_then(|contract| {
        let country = CountryCode::parse(&location.country_code)?;
        CountryPackRegistry::contract_types(country)
            .iter()
            .find(|kind| kind.id == contract.id)
            .map(|kind| kind.employment_type.as_str())
    });
    if let Some(employment_type) = employment_type {
        posting.insert("employmentType".to_owned(), json!(employment_type));
    }
    if let Some(salary) = summary.salary.as_ref().and_then(base_salary) {
        posting.insert("baseSalary".to_owned(), salary);
    }
    if let Some(until) = job.valid_through {
        posting.insert("validThrough".to_owned(), json!(until.to_string()));
    }
    Some(Value::Object(posting))
}

/// The body of a job as the public sees it: the description, then the requirements under a
/// heading in the job's language. Every text is escaped for HTML. The job page, the
/// `JobPosting`, and the XML feed show this one body.
pub fn job_body_html(job: &PublicJob) -> String {
    let mut html = description_html(&job.description);
    if job.requirements.is_empty() {
        return html;
    }
    let texts = texts(job.summary.language);
    html.push_str("<h2>");
    escape_into(&mut html, &texts.requirements_heading);
    html.push_str("</h2><ul>");
    for requirement in &job.requirements {
        html.push_str("<li><strong>");
        escape_into(&mut html, &xml_text(&requirement.name));
        html.push_str("</strong>");
        if requirement.must_have {
            html.push_str(" (");
            escape_into(&mut html, &texts.must_have);
            html.push(')');
        }
        for line in xml_text(&requirement.description).lines() {
            html.push_str("<br>");
            escape_into(&mut html, line);
        }
        html.push_str("</li>");
    }
    html.push_str("</ul>");
    html
}

/// The fixed texts of a job body, from `country_packs/generic/job_posting.<language>.json`.
#[derive(Deserialize)]
pub(crate) struct Texts {
    pub(crate) requirements_heading: String,
    pub(crate) must_have: String,
}

/// Each file is parsed once: a feed request renders thousands of job bodies.
pub(crate) fn texts(language: JobLanguage) -> &'static Texts {
    static EN_US: LazyLock<Texts> = LazyLock::new(|| {
        parse_texts(include_str!(
            "../country_packs/generic/job_posting.en-US.json"
        ))
    });
    static PT_BR: LazyLock<Texts> = LazyLock::new(|| {
        parse_texts(include_str!(
            "../country_packs/generic/job_posting.pt-BR.json"
        ))
    });
    match language {
        JobLanguage::EnUs => &EN_US,
        JobLanguage::PtBr => &PT_BR,
    }
}

fn parse_texts(text: &str) -> Texts {
    serde_json::from_str(text).expect("the committed job posting texts are valid JSON")
}

/// The English name of the country `code`, or the code for one this build does not know.
fn country_name(code: &str) -> &str {
    CountryCode::parse(code).map_or(code, |country| {
        CountryPackRegistry::english_country_name(country)
    })
}

/// `text` without the characters XML 1.0 does not allow.
pub fn xml_text(text: &str) -> String {
    text.chars()
        .filter(|c| {
            matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}'
                | '\u{10000}'..='\u{10FFFF}')
        })
        .collect()
}

fn object<const N: usize>(members: [(&str, Value); N]) -> Map<String, Value> {
    members
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// `None` for a currency this build does not know, whose decimal places are unknown.
fn base_salary(salary: &PublicSalary) -> Option<Value> {
    let exponent = Currency::parse(&salary.currency)?.minor_unit_exponent();
    let unit = match salary.period {
        SalaryPeriod::Year => "YEAR",
        SalaryPeriod::Month => "MONTH",
        SalaryPeriod::Week => "WEEK",
        SalaryPeriod::Day => "DAY",
        SalaryPeriod::Hour => "HOUR",
    };
    Some(json!({
        "@type": "MonetaryAmount",
        "currency": salary.currency,
        "value": {
            "@type": "QuantitativeValue",
            "minValue": major_units(salary.min_minor_units, exponent),
            "maxValue": major_units(salary.max_minor_units, exponent),
            "unitText": unit,
        },
    }))
}

/// An amount in minor units as a decimal string of major units, without floating point.
pub(crate) fn major_units(minor: i64, exponent: u8) -> String {
    let sign = if minor < 0 { "-" } else { "" };
    let minor = minor.unsigned_abs();
    if exponent == 0 {
        return format!("{sign}{minor}");
    }
    let scale = 10u64.pow(exponent.into());
    let width = usize::from(exponent);
    format!("{sign}{}.{:0width$}", minor / scale, minor % scale)
}

/// The description as the public job page shows it: blank lines end a paragraph or a list, a
/// line that starts with `- ` is a list item, and every character is escaped.
fn description_html(description: &str) -> String {
    let text = xml_text(description)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut html = String::new();
    // Whether the open block is a list, if one is open.
    let mut open: Option<bool> = None;
    for line in text.split('\n') {
        // Blank as the page sees it, which is JavaScript's `trim`.
        if line
            .chars()
            .all(|c| (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}')
        {
            close(&mut html, open.take());
            continue;
        }
        let item = line.strip_prefix("- ");
        let list = item.is_some();
        if open != Some(list) {
            close(&mut html, open.take());
            html.push_str(if list { "<ul>" } else { "<p>" });
            open = Some(list);
        } else if !list {
            html.push_str("<br>");
        }
        match item {
            Some(item) => {
                html.push_str("<li>");
                escape_into(&mut html, item);
                html.push_str("</li>");
            }
            None => escape_into(&mut html, line),
        }
    }
    close(&mut html, open);
    html
}

fn close(html: &mut String, list: Option<bool>) {
    if let Some(list) = list {
        html.push_str(if list { "</ul>" } else { "</p>" });
    }
}

fn escape_into(html: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            '"' => html.push_str("&quot;"),
            '\'' => html.push_str("&#39;"),
            c => html.push(c),
        }
    }
}

#[cfg(test)]
mod tests;
