//! The XML job feed (career site spec §7.7): the format Indeed, Glassdoor, and Jooble read and
//! LinkedIn's limited listings accept. The structure is fixed and written here (ADR 0014 A8).

use std::fmt::Write as _;

use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimePrinter;

use crate::country_packs::Currency;
use crate::jobs::distribution::{job_body_html, major_units, xml_text};
use crate::jobs::public::{PublicJob, PublicSalary};
use crate::jobs::{SalaryPeriod, WorkplaceType};

/// The feed of `jobs`, in the order given. `publisher` is the organization's name, and
/// `public_origin` the configured origin of the public pages, without a trailing slash.
///
/// Every value goes through [`xml_text`] and is escaped; nothing is wrapped in `CDATA`.
pub fn job_feed(
    publisher: &str,
    organization_slug: &str,
    public_origin: &str,
    built_at: Timestamp,
    jobs: &[PublicJob],
) -> String {
    let careers = format!("{public_origin}/careers/{organization_slug}");
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<source>\n");
    element(&mut xml, "publisher", publisher);
    element(&mut xml, "publisherurl", &careers);
    element(&mut xml, "lastBuildDate", &date(built_at));
    for job in jobs {
        let summary = &job.summary;
        let id = summary.id.as_uuid();
        let location = &summary.location;
        xml.push_str("<job>\n");
        element(&mut xml, "title", &summary.title);
        element(&mut xml, "date", &date(summary.opened_at));
        element(&mut xml, "referencenumber", &id.to_string());
        element(
            &mut xml,
            "url",
            &format!("{careers}/jobs/{id}?utm_source=job_feed"),
        );
        element(&mut xml, "company", &summary.business_unit_display_name);
        element(&mut xml, "city", location.city.as_deref().unwrap_or(""));
        element(
            &mut xml,
            "state",
            location.subdivision_code.as_deref().unwrap_or(""),
        );
        element(&mut xml, "country", &location.country_code);
        element(
            &mut xml,
            "postalcode",
            job.postal_code.as_deref().unwrap_or(""),
        );
        element(&mut xml, "description", &job_body_html(job));
        let salary = summary.salary.as_ref().and_then(salary_text);
        element(&mut xml, "salary", salary.as_deref().unwrap_or(""));
        let contract = summary.contract_type.as_ref();
        element(&mut xml, "jobtype", contract.map_or("", |kind| &kind.label));
        element(
            &mut xml,
            "category",
            summary.department.as_deref().unwrap_or(""),
        );
        if summary.workplace_type == WorkplaceType::Remote {
            element(&mut xml, "remotetype", "Fully remote");
        }
        xml.push_str("</job>\n");
    }
    xml.push_str("</source>\n");
    xml
}

/// `Thu, 10 Dec 2026 12:00:00 GMT`, or empty for a year the format cannot write.
fn date(at: Timestamp) -> String {
    DateTimePrinter::new()
        .timestamp_to_rfc9110_string(&at)
        .unwrap_or_default()
}

/// `None` for a currency this build does not know, whose decimal places are unknown.
fn salary_text(salary: &PublicSalary) -> Option<String> {
    let exponent = Currency::parse(&salary.currency)?.minor_unit_exponent();
    let period = match salary.period {
        SalaryPeriod::Year => "year",
        SalaryPeriod::Month => "month",
        SalaryPeriod::Week => "week",
        SalaryPeriod::Day => "day",
        SalaryPeriod::Hour => "hour",
    };
    Some(format!(
        "{} - {} {} per {period}",
        major_units(salary.min_minor_units, exponent),
        major_units(salary.max_minor_units, exponent),
        salary.currency
    ))
}

fn element(xml: &mut String, name: &str, text: &str) {
    if text.is_empty() {
        let _ = writeln!(xml, "<{name}/>");
        return;
    }
    let _ = write!(xml, "<{name}>");
    for c in xml_text(text).chars() {
        match c {
            '&' => xml.push_str("&amp;"),
            '<' => xml.push_str("&lt;"),
            '>' => xml.push_str("&gt;"),
            '"' => xml.push_str("&quot;"),
            '\'' => xml.push_str("&apos;"),
            // A parser turns a literal carriage return into a line feed.
            '\r' => xml.push_str("&#13;"),
            c => xml.push(c),
        }
    }
    let _ = writeln!(xml, "</{name}>");
}

#[cfg(test)]
mod tests;
