//! What each page under `/careers/` holds: its head values and the readable content of
//! `#server-page` (ADR 0025 §3). Every stored value goes through [`super::escape`].

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::Deserialize;
use serde_json::json;

use super::escape::{html_attribute, html_text, script_json};
use super::shell::Head;
use crate::career_site::document::{CareerSiteBlock, CareerSiteFeature};
use crate::career_site::public::PublicSite;
use crate::country_packs::Currency;
use crate::jobs::distribution::{description_html, job_posting, major_units};
use crate::jobs::public::{PublicJob, PublicJobSummary};
use crate::jobs::{JobLanguage, SalaryPeriod, WorkplaceType};

/// The fixed texts of one language.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Texts {
    pub(super) requirements: String,
    pub(super) optional_requirement: String,
    pub(super) apply: String,
    pub(super) location: String,
    pub(super) workplace: String,
    pub(super) contract: String,
    pub(super) salary: String,
    pub(super) department: String,
    pub(super) open_positions: String,
    pub(super) career_sites: String,
    pub(super) closed_title: String,
    pub(super) closed_body: String,
    pub(super) see_open_jobs: String,
    pub(super) workplace_types: BTreeMap<String, String>,
    pub(super) periods: BTreeMap<String, String>,
    /// By contract type ID; a type without one shows its pack's label.
    pub(super) contract_types: BTreeMap<String, String>,
}

pub(super) fn texts(language: JobLanguage) -> &'static Texts {
    fn parse(json: &str) -> Texts {
        serde_json::from_str(json).expect("the committed texts of the public pages are valid")
    }
    static EN_US: LazyLock<Texts> = LazyLock::new(|| {
        parse(include_str!(
            "../country_packs/generic/public_pages.en-US.json"
        ))
    });
    static PT_BR: LazyLock<Texts> = LazyLock::new(|| {
        parse(include_str!(
            "../country_packs/generic/public_pages.pt-BR.json"
        ))
    });
    match language {
        JobLanguage::EnUs => &EN_US,
        JobLanguage::PtBr => &PT_BR,
    }
}

/// The pages bring their own style: the classes of the web app's build are not theirs, and its
/// reset flattens headings and lists.
const STYLE: &str = "<style>\
#server-page{max-width:48rem;margin:0 auto;padding:2rem 1.25rem;line-height:1.6;font-family:system-ui,sans-serif}\
#server-page h1{font-size:2rem;font-weight:700;line-height:1.25;margin:0 0 1rem}\
#server-page h2{font-size:1.375rem;font-weight:600;margin:2rem 0 .75rem}\
#server-page h3{font-size:1.125rem;font-weight:600;margin:1rem 0 .25rem}\
#server-page p{margin:0 0 .75rem}\
#server-page ul{list-style:disc;padding-left:1.5rem;margin:0 0 .75rem}\
#server-page a{text-decoration:underline}\
#server-page dt{font-weight:600}\
#server-page dd{margin:0 0 .5rem}\
</style>";

/// A page: what goes into the head, and the content of `#server-page`.
#[derive(Debug)]
pub struct Page {
    pub head: Head,
    pub content: String,
}

const DESCRIPTION_LIMIT: usize = 160;

/// The description of a page: the first 160 characters of a plain text, cut at a word boundary.
/// The web app has the same rule and the same test cases.
pub fn excerpt(text: &str) -> Option<String> {
    // White space and line starts as JavaScript sees them.
    let space = |c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}';
    let plain = text
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .map(|line| line.strip_prefix("- ").unwrap_or(line))
        .flat_map(|line| line.split(space))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if plain.is_empty() {
        return None;
    }
    let Some((limit, _)) = plain.char_indices().nth(DESCRIPTION_LIMIT) else {
        return Some(plain);
    };
    let (window, after) = plain.split_at(limit);
    let cut = if after.starts_with(' ') {
        window.len()
    } else {
        window.rfind(' ').unwrap_or(window.len())
    };
    Some(plain[..cut].to_owned())
}

fn element(html: &mut String, name: &str, text: &str) {
    html.push_str(&format!("<{name}>{}</{name}>", html_text(text)));
}

fn link(html: &mut String, address: &str, text: &str) {
    html.push_str(&format!(
        r#"<a href="{}">{}</a>"#,
        html_attribute(address),
        html_text(text)
    ));
}

fn term(html: &mut String, name: &str, value: &str) {
    element(html, "dt", name);
    element(html, "dd", value);
}

pub(super) fn place(job: &PublicJobSummary) -> String {
    let location = &job.location;
    let subdivision = location.subdivision_code.as_deref().map(|code| {
        code.split_once('-')
            .map_or(code, |(_, subdivision)| subdivision)
    });
    [
        location.city.as_deref(),
        subdivision,
        Some(location.country_code.as_str()),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ")
}

pub(super) fn workplace(texts: &Texts, kind: WorkplaceType) -> &str {
    &texts.workplace_types[kind.as_str()]
}

pub(super) fn salary(texts: &Texts, job: &PublicJobSummary) -> Option<String> {
    let salary = job.salary.as_ref()?;
    let exponent = Currency::parse(&salary.currency)?.minor_unit_exponent();
    let period: SalaryPeriod = salary.period;
    Some(format!(
        "{} {} – {} {}",
        salary.currency,
        major_units(salary.min_minor_units, exponent),
        major_units(salary.max_minor_units, exponent),
        texts.periods[period.as_str()]
    ))
}

fn job_list(html: &mut String, organization: &str, jobs: &[PublicJobSummary]) {
    if jobs.is_empty() {
        return;
    }
    html.push_str("<ul>");
    for job in jobs {
        html.push_str("<li>");
        let address = format!("/careers/{organization}/jobs/{}", job.id.as_uuid());
        link(html, &address, &job.title);
        let details = format!(
            " · {} · {}",
            place(job),
            workplace(texts(job.language), job.workplace_type)
        );
        html.push_str(&html_text(&details));
        html.push_str("</li>");
    }
    html.push_str("</ul>");
}

/// The page of an open job, with its `JobPosting` when the public origin is configured.
pub fn job_page(job: &PublicJob, origin: Option<&str>) -> Page {
    let summary = &job.summary;
    let texts = texts(summary.language);
    let organization = &job.organization_slug;
    let id = summary.id.as_uuid();
    let mut html = String::from(STYLE);
    html.push_str("<main>");
    element(&mut html, "h1", &summary.title);
    element(&mut html, "p", &summary.business_unit_display_name);
    html.push_str("<dl>");
    term(&mut html, &texts.location, &place(summary));
    term(
        &mut html,
        &texts.workplace,
        workplace(texts, summary.workplace_type),
    );
    if let Some(contract) = &summary.contract_type {
        let label = texts
            .contract_types
            .get(&contract.id)
            .unwrap_or(&contract.label);
        term(&mut html, &texts.contract, label);
    }
    if let Some(salary) = salary(texts, summary) {
        term(&mut html, &texts.salary, &salary);
    }
    if let Some(department) = &summary.department {
        term(&mut html, &texts.department, department);
    }
    html.push_str("</dl>");
    html.push_str(&description_html(&job.description));
    if !job.requirements.is_empty() {
        element(&mut html, "h2", &texts.requirements);
        html.push_str("<ul>");
        for requirement in &job.requirements {
            html.push_str("<li><strong>");
            html.push_str(&html_text(&requirement.name));
            html.push_str("</strong>");
            if !requirement.must_have {
                html.push_str(&html_text(&format!(" ({})", texts.optional_requirement)));
            }
            if !requirement.description.is_empty() {
                html.push_str(": ");
                html.push_str(&html_text(&requirement.description));
            }
            html.push_str("</li>");
        }
        html.push_str("</ul>");
    }
    html.push_str("<p>");
    link(
        &mut html,
        &format!("/careers/{organization}/jobs/{id}/apply"),
        &texts.apply,
    );
    html.push_str("</p></main>");
    if let Some(origin) = origin {
        script(&mut html, &job_posting(job, origin));
    }
    Page {
        head: Head {
            language: summary.language.as_str(),
            title: format!("{} - {}", summary.title, summary.business_unit_display_name),
            description: excerpt(&job.description),
            image: job.logo_url.clone(),
            canonical: origin.map(|origin| format!("{origin}/careers/{organization}/jobs/{id}")),
        },
        content: html,
    }
}

fn script(html: &mut String, json_ld: &serde_json::Value) {
    html.push_str(r#"<script type="application/ld+json">"#);
    html.push_str(&script_json(json_ld));
    html.push_str("</script>");
}

fn features(html: &mut String, title: &str, items: &[CareerSiteFeature]) {
    element(html, "h2", title);
    for item in items {
        element(html, "h3", &item.title);
        element(html, "p", &item.description);
    }
}

/// The page of a published career site, with the open jobs of its unit.
pub fn site_page(
    organization: &str,
    site: &PublicSite,
    jobs: &[PublicJobSummary],
    origin: Option<&str>,
) -> Page {
    let mut html = String::from(STYLE);
    html.push_str("<main>");
    let mut description = None;
    for block in &site.document.blocks {
        match block {
            CareerSiteBlock::Hero {
                headline,
                subheadline,
                ..
            } => {
                element(&mut html, "h1", headline);
                element(&mut html, "p", subheadline);
                if description.is_none() {
                    description = excerpt(subheadline);
                }
            }
            CareerSiteBlock::StatsStrip { items, .. } => {
                html.push_str("<ul>");
                for item in items {
                    element(&mut html, "li", &format!("{} {}", item.value, item.label));
                }
                html.push_str("</ul>");
            }
            CareerSiteBlock::CultureValues { title, items, .. }
            | CareerSiteBlock::BenefitsGrid { title, items, .. } => {
                features(&mut html, title, items);
            }
            CareerSiteBlock::TeamTestimonials { title, items, .. } => {
                element(&mut html, "h2", title);
                for item in items {
                    element(&mut html, "blockquote", &item.quote);
                    element(
                        &mut html,
                        "p",
                        &format!("{} {}", item.author_name, item.author_role),
                    );
                }
            }
            CareerSiteBlock::OpenRolesBoard { title, .. } => {
                element(&mut html, "h2", title);
                job_list(&mut html, organization, jobs);
            }
            CareerSiteBlock::FaqAccordion { title, items, .. } => {
                element(&mut html, "h2", title);
                for item in items {
                    element(&mut html, "h3", &item.question);
                    element(&mut html, "p", &item.answer);
                }
            }
            CareerSiteBlock::CtaBanner { headline, .. } => element(&mut html, "h2", headline),
            CareerSiteBlock::HiringProcess {
                title,
                subtitle,
                steps,
                ..
            } => {
                element(&mut html, "h2", title);
                element(&mut html, "p", subtitle);
                html.push_str("<ol>");
                for step in steps {
                    html.push_str("<li>");
                    element(&mut html, "h3", &step.title);
                    element(&mut html, "p", &step.duration_hint);
                    element(&mut html, "p", &step.description);
                    html.push_str("</li>");
                }
                html.push_str("</ol>");
            }
            CareerSiteBlock::ProblemSpaces { title, items, .. } => {
                features(&mut html, title, items);
            }
            CareerSiteBlock::TalentPoolCta {
                headline,
                description,
                ..
            } => {
                element(&mut html, "h2", headline);
                element(&mut html, "p", description);
            }
            CareerSiteBlock::WorkModelHighlight {
                title,
                model_summary,
                highlights,
                ..
            } => {
                element(&mut html, "h2", title);
                element(&mut html, "p", model_summary);
                for item in highlights {
                    element(&mut html, "h3", &item.title);
                    element(&mut html, "p", &item.description);
                }
            }
        }
    }
    html.push_str("</main>");
    let canonical =
        origin.map(|origin| format!("{origin}/careers/{organization}/{}", site.career_site_slug));
    let logo = site.document.theme.logo_url.clone();
    if let Some(address) = &canonical {
        let mut json_ld = json!({
            "@context": "https://schema.org/",
            "@type": "Organization",
            "name": site.display_name,
            "url": address,
        });
        if let Some(logo) = &logo {
            json_ld["logo"] = json!(logo);
        }
        script(&mut html, &json_ld);
    }
    Page {
        head: Head {
            language: site.language.as_str(),
            title: site.display_name.clone(),
            description,
            image: logo,
            canonical,
        },
        content: html,
    }
}

/// The page of an organization: its published sites, as slug and name, and its open jobs.
pub fn organization_page(
    organization: &str,
    name: &str,
    language: JobLanguage,
    sites: &[(String, String)],
    jobs: &[PublicJobSummary],
    origin: Option<&str>,
) -> Page {
    let texts = texts(language);
    let mut html = String::from(STYLE);
    html.push_str("<main>");
    element(&mut html, "h1", name);
    if !sites.is_empty() {
        element(&mut html, "h2", &texts.career_sites);
        html.push_str("<ul>");
        for (slug, site) in sites {
            html.push_str("<li>");
            link(&mut html, &format!("/careers/{organization}/{slug}"), site);
            html.push_str("</li>");
        }
        html.push_str("</ul>");
    }
    if !jobs.is_empty() {
        element(&mut html, "h2", &texts.open_positions);
        job_list(&mut html, organization, jobs);
    }
    html.push_str("</main>");
    Page {
        head: Head {
            language: language.as_str(),
            title: name.to_owned(),
            description: None,
            image: None,
            canonical: origin.map(|origin| format!("{origin}/careers/{organization}")),
        },
        content: html,
    }
}

/// The page of a job that was public and has closed. It shows nothing of the job.
/// `organization` is given when it still has something public to link to.
pub fn closed_page(language: JobLanguage, organization: Option<&str>) -> Page {
    let texts = texts(language);
    let mut html = String::from(STYLE);
    html.push_str("<main>");
    element(&mut html, "h1", &texts.closed_title);
    element(&mut html, "p", &texts.closed_body);
    if let Some(organization) = organization {
        html.push_str("<p>");
        link(
            &mut html,
            &format!("/careers/{organization}"),
            &texts.see_open_jobs,
        );
        html.push_str("</p>");
    }
    html.push_str("</main>");
    Page {
        head: Head {
            language: language.as_str(),
            title: texts.closed_title.clone(),
            description: Some(texts.closed_body.clone()),
            image: None,
            canonical: None,
        },
        content: html,
    }
}

#[cfg(test)]
mod tests;
