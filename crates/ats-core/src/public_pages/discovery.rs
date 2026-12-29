//! The files that search engines and AI assistants read (Career Builder v2 spec §8.3, §9;
//! ADR 0025 §9): `robots.txt`, the sitemaps and the llms files. Absolute addresses start with
//! `origin`, which is `PUBLIC_ORIGIN` without a trailing slash. A stored value is written only
//! through [`super::escape`].
//!
//! The headings of a whole file are `en-US`; what is said about one job is in its language.

use std::sync::LazyLock;

use jiff::Timestamp;
use serde::Deserialize;

use super::escape::{markdown_block, markdown_text, yaml_string};
use super::pages::{place, salary, texts, workplace};
use crate::business_units::IndustryVertical;
use crate::jobs::distribution::texts as body_texts;
use crate::jobs::public::PublicJobSummary;
use crate::jobs::public::discovery::{JobText, Listing};
use crate::jobs::{JobLanguage, WorkplaceType};
use crate::organizations::PublicOrganization;

/// The largest `llms-full.txt` of an organization, in bytes (ADR 0025 §9).
pub const MAX_FULL_TEXT: usize = 5 * 1024 * 1024;

/// The crawlers that `robots.txt` names.
const CRAWLERS: [&str; 7] = [
    "Googlebot",
    "OAI-SearchBot",
    "GPTBot",
    "ClaudeBot",
    "Claude-SearchBot",
    "PerplexityBot",
    "Google-Extended",
];

/// What a crawler may read. The longest matching rule wins.
const ALLOWED: [&str; 5] = [
    "/careers/",
    "/sitemap.xml",
    "/llms.txt",
    "/llms-full.txt",
    "/v1/public/",
];

/// The staff app, sign-in, the API, and every page whose address can hold a token.
const DISALLOWED: [&str; 19] = [
    "/_app",
    "/analytics",
    "/api",
    "/auth",
    "/business-units",
    "/candidates",
    "/careers/*/*/talent-pool",
    "/careers/*/jobs/*/apply",
    "/interviews",
    "/jobs",
    "/offer",
    "/pipeline",
    "/privacy/",
    "/referrals",
    "/schedule",
    "/screening",
    "/settings",
    "/talent-pool",
    "/v1/",
];

/// One group for the named crawlers and for every other: a crawler reads only the most specific
/// group that names it.
pub fn robots_txt(origin: Option<&str>) -> String {
    let mut text = String::new();
    for crawler in CRAWLERS.iter().chain(&["*"]) {
        text.push_str(&format!("User-agent: {crawler}\n"));
    }
    for path in ALLOWED {
        text.push_str(&format!("Allow: {path}\n"));
    }
    for path in DISALLOWED {
        text.push_str(&format!("Disallow: {path}\n"));
    }
    if let Some(origin) = origin {
        text.push_str(&format!("\nSitemap: {origin}/sitemap.xml\n"));
    }
    text
}

/// The address of an organization's page.
fn organization_url(origin: &str, organization: &str) -> String {
    format!("{origin}/careers/{organization}")
}

fn job_url(origin: &str, organization: &str, job: &PublicJobSummary) -> String {
    let base = organization_url(origin, organization);
    format!("{base}/jobs/{}", job.id.as_uuid())
}

fn xml_escaped(value: &str) -> String {
    super::escape::html_text(value)
}

fn sitemap(
    root: &str,
    entry: &str,
    addresses: impl Iterator<Item = (String, Timestamp)>,
) -> String {
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <{root} xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n"
    );
    for (address, changed) in addresses {
        let address = xml_escaped(&address);
        xml.push_str(&format!(
            "<{entry}><loc>{address}</loc><lastmod>{changed}</lastmod></{entry}>\n"
        ));
    }
    xml.push_str(&format!("</{root}>\n"));
    xml
}

/// `/sitemap.xml`: the index of the organizations' sitemaps.
pub fn sitemap_index(origin: &str, organizations: &[PublicOrganization]) -> String {
    sitemap(
        "sitemapindex",
        "sitemap",
        organizations.iter().map(|organization| {
            let url = organization_url(origin, &organization.slug);
            (format!("{url}/sitemap.xml"), organization.changed_at)
        }),
    )
}

/// `/careers/{org}/sitemap.xml`: its published sites, and its open jobs whose `valid_through`
/// has not passed at `now`.
pub fn organization_sitemap(
    origin: &str,
    organization: &str,
    listing: &Listing,
    now: Timestamp,
) -> String {
    let base = organization_url(origin, organization);
    let sites = listing
        .sites
        .iter()
        .map(|site| (format!("{base}/{}", site.slug), site.published_at));
    let jobs = listing
        .jobs
        .iter()
        .filter(|job| job.valid_through.is_none_or(|until| now < until))
        .map(|job| (job_url(origin, organization, &job.summary), job.updated_at));
    sitemap("urlset", "url", sites.chain(jobs))
}

fn index(origin: &str, organizations: &[PublicOrganization], file: &str) -> String {
    let mut text = String::from("# Careers\n\n> Organizations with open jobs or career sites.\n");
    if !organizations.is_empty() {
        text.push_str("\n## Organizations\n\n");
    }
    for organization in organizations {
        let name = markdown_text(&organization.name);
        let url = organization_url(origin, &organization.slug);
        text.push_str(&format!("- [{name}]({url}/{file})\n"));
    }
    text
}

/// `/llms.txt`.
pub fn llms(origin: &str, organizations: &[PublicOrganization]) -> String {
    index(origin, organizations, "llms.txt")
}

/// `/llms-full.txt`: an index of the organizations' full files (ADR 0025 §9).
pub fn llms_full(origin: &str, organizations: &[PublicOrganization]) -> String {
    index(origin, organizations, "llms-full.txt")
}

/// The fixed texts about one job that the HTML pages have no use for. The others are theirs.
#[derive(Debug, Deserialize)]
struct Texts {
    team: String,
    description: String,
}

fn own_texts(language: JobLanguage) -> &'static Texts {
    fn parse(json: &str) -> Texts {
        serde_json::from_str(json).expect("the discovery texts hold every member")
    }
    static EN_US: LazyLock<Texts> = LazyLock::new(|| {
        parse(include_str!(
            "../country_packs/generic/discovery.en-US.json"
        ))
    });
    static PT_BR: LazyLock<Texts> = LazyLock::new(|| {
        parse(include_str!(
            "../country_packs/generic/discovery.pt-BR.json"
        ))
    });
    match language {
        JobLanguage::EnUs => &EN_US,
        JobLanguage::PtBr => &PT_BR,
    }
}

fn workplace_text(job: &PublicJobSummary) -> &'static str {
    workplace(texts(job.language), job.workplace_type)
}

fn location(job: &PublicJobSummary) -> String {
    markdown_text(&place(job))
}

fn pay(job: &PublicJobSummary) -> Option<String> {
    salary(texts(job.language), job)
}

/// The name of a vertical, in the language of the file's headings.
fn vertical_name(vertical: IndustryVertical) -> &'static str {
    match vertical {
        IndustryVertical::TechStartup => "Technology",
        IndustryVertical::LogisticsSupplyChain => "Logistics and supply chain",
        IndustryVertical::Healthcare => "Healthcare",
        IndustryVertical::RetailSupermarkets => "Retail and supermarkets",
        IndustryVertical::BankingFintech => "Banking and fintech",
        IndustryVertical::HrConsulting => "HR and consulting",
        IndustryVertical::EnergyUtilities => "Energy and utilities",
        IndustryVertical::Education => "Education",
        IndustryVertical::ManufacturingIndustry => "Manufacturing",
        IndustryVertical::RealEstateConstruction => "Real estate and construction",
        IndustryVertical::HospitalityTravel => "Hospitality and travel",
        IndustryVertical::CorporateServices => "Corporate services",
        IndustryVertical::Other => "Other",
    }
}

/// `/careers/{org}/llms.txt`.
pub fn organization_llms(origin: &str, organization: &str, listing: &Listing) -> String {
    let base = organization_url(origin, organization);
    let name = markdown_text(&listing.organization_name);
    let mut text = format!("# {name}\n\n> Open jobs and career sites of {name}.\n");
    if !listing.units.is_empty() {
        text.push_str("\n## Companies\n\n");
    }
    for unit in &listing.units {
        let facts = [
            unit.industry_vertical
                .map(|vertical| vertical_name(vertical).to_owned()),
            unit.company_summary.as_deref().map(markdown_text),
        ];
        let facts: Vec<String> = facts.into_iter().flatten().collect();
        text.push_str(&format!(
            "- {}: {}\n",
            markdown_text(&unit.display_name),
            facts.join(". "),
        ));
    }
    if !listing.sites.is_empty() {
        text.push_str("\n## Career sites\n\n");
    }
    for site in &listing.sites {
        let name = markdown_text(&site.display_name);
        text.push_str(&format!("- [{name}]({base}/{})\n", site.slug));
    }
    if !listing.jobs.is_empty() {
        text.push_str("\n## Open jobs\n\n");
    }
    for job in &listing.jobs {
        let job = &job.summary;
        let url = job_url(origin, organization, job);
        let mut facts = vec![workplace_text(job).to_owned(), location(job)];
        facts.extend(pay(job).map(|value| markdown_text(&value)));
        text.push_str(&format!(
            "- [{}]({url}): {}. [Markdown]({url}.md)\n",
            markdown_text(&job.title),
            facts.join("; "),
        ));
    }
    // The public list answers only while a job is open.
    if !listing.jobs.is_empty() {
        text.push_str(&format!(
            "\n## API\n\n- [Open jobs as JSON]({origin}/v1/public/organizations/{organization}/jobs)\n"
        ));
    }
    text
}

/// One job under its title: its facts, description and requirements.
fn job_section(origin: &str, organization: &str, job: &JobText) -> String {
    let summary = &job.summary;
    let texts = texts(summary.language);
    let own = own_texts(summary.language);
    let url = job_url(origin, organization, summary);
    let mut section = String::new();
    let mut fact = |name: &str, value: &str| {
        section.push_str(&format!("- {name}: {value}\n"));
    };
    fact(
        &own.team,
        &markdown_text(&summary.business_unit_display_name),
    );
    fact(&texts.workplace, workplace_text(summary));
    fact(&texts.location, &location(summary));
    if let Some(value) = pay(summary) {
        fact(&texts.salary, &markdown_text(&value));
    }
    fact(&texts.apply, &format!("[{}]({url}/apply)", texts.apply));
    let description = markdown_block(&job.description);
    if !description.is_empty() {
        section.push_str(&format!("\n### {}\n\n{description}\n", own.description));
    }
    let body = body_texts(summary.language);
    if !job.requirements.is_empty() {
        section.push_str(&format!("\n### {}\n\n", body.requirements_heading));
    }
    for requirement in &job.requirements {
        section.push_str(&format!("- {}", markdown_text(&requirement.name)));
        if requirement.must_have {
            section.push_str(&format!(" ({})", body.must_have));
        }
        let description = markdown_text(&requirement.description);
        if !description.is_empty() {
            section.push_str(&format!(": {description}"));
        }
        section.push('\n');
    }
    section
}

/// The Markdown page of a job that was public and has closed. It shows nothing of the job.
/// `organization` is given when it still has something public to link to.
pub fn closed_markdown(origin: &str, language: JobLanguage, organization: Option<&str>) -> String {
    let texts = texts(language);
    let mut text = format!("# {}\n\n{}\n", texts.closed_title, texts.closed_body);
    if let Some(organization) = organization {
        let url = organization_url(origin, organization);
        text.push_str(&format!("\n[{}]({url})\n", texts.see_open_jobs));
    }
    text
}

/// The Markdown page of one job, `/careers/{org}/jobs/{jobId}.md`: YAML front matter with the
/// fields the job has, then its title and texts.
pub fn job_markdown(origin: &str, organization: &str, job: &JobText) -> String {
    let summary = &job.summary;
    let url = job_url(origin, organization, summary);
    let workplace = match summary.workplace_type {
        WorkplaceType::Onsite => "onsite",
        WorkplaceType::Hybrid => "hybrid",
        WorkplaceType::Remote => "remote",
    };
    let mut text = String::from("---\n");
    let mut field = |key: &str, value: &str| {
        text.push_str(&format!("{key}: {}\n", yaml_string(value)));
    };
    field("title", &summary.title);
    field("company", &summary.business_unit_display_name);
    field("workplace_type", workplace);
    field("location", &place(summary));
    if let Some(value) = pay(summary) {
        field("salary", &value);
    }
    field("apply_url", &format!("{url}/apply"));
    field("posted_at", &summary.opened_at.to_string());
    let title = markdown_text(&summary.title);
    let section = job_section(origin, organization, job);
    text.push_str(&format!("---\n\n# {title}\n\n{section}"));
    text
}

/// `/careers/{org}/llms-full.txt`, built one job at a time, newest first.
#[derive(Debug)]
pub struct FullText {
    origin: String,
    organization: String,
    jobs: String,
    max: usize,
    cut: bool,
}

impl FullText {
    /// A file of at most `max` bytes and its heading.
    pub fn new(origin: &str, organization: &str, max: usize) -> Self {
        Self {
            origin: origin.to_owned(),
            organization: organization.to_owned(),
            jobs: String::new(),
            max,
            cut: false,
        }
    }

    /// Adds `job`, unless the file would be too large: then it answers `false`, and the file
    /// says that the list goes on.
    pub fn push(&mut self, job: &JobText) -> bool {
        let title = markdown_text(&job.summary.title);
        let section = job_section(&self.origin, &self.organization, job);
        let section = format!("\n## {title}\n\n{section}");
        if self.jobs.len() + section.len() > self.max {
            self.cut = true;
            return false;
        }
        self.jobs.push_str(&section);
        true
    }

    /// The whole file. The heading and the closing note are not counted against the limit.
    pub fn finish(self, organization_name: &str) -> String {
        let name = markdown_text(organization_name);
        let mut text = format!("# {name}\n\n> Every open job of {name}.\n");
        text.push_str(&self.jobs);
        if self.cut {
            let url = organization_url(&self.origin, &self.organization);
            text.push_str(&format!(
                "\nThe list goes on: [every open job]({url}/llms.txt).\n"
            ));
        }
        text
    }
}

#[cfg(test)]
mod tests;
