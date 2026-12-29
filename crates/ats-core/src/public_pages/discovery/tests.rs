use proptest::prelude::*;
use pulldown_cmark::{Event, Parser, Tag};

use super::*;
use crate::business_units::IndustryVertical;
use crate::ids::JobId;
use crate::jobs::public::discovery::{ListedJob, ListedSite, ListedUnit};
use crate::jobs::public::{PublicLocation, PublicRequirement};

const ORIGIN: &str = "https://jobs.example.com";

fn summary(title: &str) -> PublicJobSummary {
    PublicJobSummary {
        id: JobId::from_uuid(uuid::Uuid::nil()),
        title: title.to_owned(),
        language: JobLanguage::EnUs,
        business_unit_display_name: "Acme Cloud".to_owned(),
        location: PublicLocation {
            country_code: "US".to_owned(),
            subdivision_code: Some("US-TX".to_owned()),
            city: Some("Austin".to_owned()),
        },
        workplace_type: WorkplaceType::Hybrid,
        contract_type: None,
        salary: None,
        department: None,
        career_site_slug: None,
        opened_at: Timestamp::UNIX_EPOCH,
    }
}

fn listing(title: &str) -> Listing {
    Listing {
        organization_name: "Acme".to_owned(),
        sites: vec![ListedSite {
            slug: "cloud".to_owned(),
            display_name: "Acme Cloud".to_owned(),
            published_at: Timestamp::UNIX_EPOCH,
        }],
        jobs: vec![ListedJob {
            summary: summary(title),
            updated_at: Timestamp::UNIX_EPOCH,
            valid_through: None,
        }],
        units: vec![ListedUnit {
            display_name: title.to_owned(),
            industry_vertical: Some(IndustryVertical::TechStartup),
            company_summary: Some(title.to_owned()),
        }],
    }
}

fn job(title: &str, description: &str) -> JobText {
    JobText {
        summary: summary(title),
        description: description.to_owned(),
        requirements: vec![PublicRequirement {
            name: "Rust".to_owned(),
            description: "Production services.".to_owned(),
            must_have: true,
        }],
    }
}

/// The headings and link targets a Markdown reader finds.
fn outline(markdown: &str) -> (Vec<String>, Vec<String>) {
    let (mut headings, mut links) = (Vec::new(), Vec::new());
    for event in Parser::new(markdown) {
        match event {
            Event::Start(Tag::Heading { level, .. }) => headings.push(level.to_string()),
            Event::Start(Tag::Link { dest_url, .. }) => links.push(dest_url.into_string()),
            _ => {}
        }
    }
    (headings, links)
}

#[test]
fn robots_allows_the_public_pages_and_refuses_the_private_ones() {
    let text = robots_txt(Some(ORIGIN));
    let lines: Vec<&str> = text.lines().collect();
    // One group: every crawler line comes before the first rule.
    assert_eq!(lines[0], "User-agent: Googlebot");
    assert_eq!(lines[7], "User-agent: *");
    for line in [
        "User-agent: ClaudeBot",
        "Allow: /careers/",
        "Allow: /v1/public/",
        "Disallow: /careers/*/jobs/*/apply",
        "Disallow: /careers/*/*/talent-pool",
        "Disallow: /privacy/",
        "Disallow: /schedule",
        "Disallow: /screening",
        "Disallow: /offer",
        "Disallow: /settings",
        "Sitemap: https://jobs.example.com/sitemap.xml",
    ] {
        assert!(lines.contains(&line), "{line}");
    }
    assert!(!robots_txt(None).contains("Sitemap"));
}

#[test]
fn an_organization_sitemap_lists_its_sites_and_jobs_with_their_last_change() {
    let xml = organization_sitemap(ORIGIN, "acme", &listing("Engineer"), Timestamp::UNIX_EPOCH);
    assert!(xml.contains(
        "<url><loc>https://jobs.example.com/careers/acme/cloud</loc>\
         <lastmod>1970-01-01T00:00:00Z</lastmod></url>"
    ));
    assert!(xml.contains(
        "<loc>https://jobs.example.com/careers/acme/jobs/00000000-0000-0000-0000-000000000000</loc>"
    ));
}

#[test]
fn the_llms_file_of_an_organization_lists_each_job_with_its_markdown_page() {
    let text = organization_llms(ORIGIN, "acme", &listing("Engineer"));
    let url = "https://jobs.example.com/careers/acme/jobs/00000000-0000-0000-0000-000000000000";
    assert!(
        text.contains(&format!(
            "- [Engineer]({url}): Hybrid; Austin, US\\-TX, US. [Markdown]({url}.md)\n"
        )) || text.contains(&format!(
            "- [Engineer]({url}): Hybrid; Austin, TX, US. [Markdown]({url}.md)\n"
        )),
        "{text}"
    );
    assert!(text.contains("(https://jobs.example.com/v1/public/organizations/acme/jobs)"));
    assert!(!text.to_lowercase().contains("benefit"));
}

#[test]
fn the_full_text_uses_the_language_of_the_job() {
    let mut portuguese = job("Engenheira", "Construa serviços.");
    portuguese.summary.language = JobLanguage::PtBr;
    let mut full = FullText::new(ORIGIN, "acme", MAX_FULL_TEXT);
    assert!(full.push(&portuguese));
    let text = full.finish("Acme");
    for line in [
        "## Engenheira",
        "- Modelo de trabalho: Híbrido",
        "### Descrição",
        "### Requisitos",
        "- Rust (Obrigatório): Production services.",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
}

/// Every public text of a job marks the required items and leaves the optional ones unmarked.
#[test]
fn the_markdown_of_a_job_marks_only_its_required_items() {
    for (language, heading, mark) in [
        (JobLanguage::EnUs, "Requirements", "Must have"),
        (JobLanguage::PtBr, "Requisitos", "Obrigatório"),
    ] {
        let mut two = job("Engineer", "Build.");
        two.summary.language = language;
        two.requirements.push(PublicRequirement {
            name: "Go".to_owned(),
            description: String::new(),
            must_have: false,
        });
        let mut full = FullText::new(ORIGIN, "acme", MAX_FULL_TEXT);
        assert!(full.push(&two));
        for text in [job_markdown(ORIGIN, "acme", &two), full.finish("Acme")] {
            let section = format!("### {heading}\n\n- Rust ({mark}): Production services.\n- Go\n");
            assert!(text.contains(&section), "{section}: {text}");
        }
    }
}

#[test]
fn the_full_text_stops_before_a_job_that_would_pass_the_limit() {
    let one = job("Engineer", &"word ".repeat(100));
    let mut full = FullText::new(ORIGIN, "acme", 1_000);
    assert!(full.push(&one));
    assert!(!full.push(&one));
    let text = full.finish("Acme");
    assert_eq!(text.matches("## Engineer").count(), 1);
    assert!(text.ends_with(
        "The list goes on: [every open job](https://jobs.example.com/careers/acme/llms.txt).\n"
    ));
}

/// The front matter of a job's Markdown page.
fn front_matter(page: &str) -> yaml_rust2::Yaml {
    let front = page.strip_prefix("---\n").unwrap();
    let front = &front[..front.find("\n---\n").unwrap() + 1];
    yaml_rust2::YamlLoader::load_from_str(front)
        .unwrap()
        .remove(0)
}

#[test]
fn a_job_page_has_the_front_matter_of_the_fields_the_job_has() {
    let page = job_markdown(ORIGIN, "acme", &job("Engineer", "Build."));
    let front = front_matter(&page);
    assert_eq!(front["title"].as_str(), Some("Engineer"));
    assert_eq!(front["company"].as_str(), Some("Acme Cloud"));
    assert_eq!(front["workplace_type"].as_str(), Some("hybrid"));
    assert_eq!(front["location"].as_str(), Some("Austin, TX, US"));
    assert!(front["salary"].is_badvalue());
    assert_eq!(front["posted_at"].as_str(), Some("1970-01-01T00:00:00Z"));
    assert!(front["apply_url"].as_str().unwrap().ends_with("/apply"));
    assert!(page.contains("\n# Engineer\n"));
}

proptest! {
    #[test]
    fn a_stored_value_adds_no_front_matter_key(value in any::<String>()) {
        let mut hostile = job(&value, &value);
        hostile.summary.business_unit_display_name = value.clone();
        hostile.summary.location.city = Some(format!("{value}\n---\nkey: 1"));
        let page = job_markdown(ORIGIN, "acme", &hostile);
        let front = front_matter(&page);
        prop_assert_eq!(front.as_hash().map(|map| map.len()), Some(6));
    }
    #[test]
    fn a_stored_value_adds_no_heading_and_no_link(
        value in prop_oneof![any::<String>(), Just("x\n# h [a](http://b.c) <http://d.e>".to_owned())]
    ) {
        // An empty description has no section.
        prop_assume!(!markdown_text(&value).is_empty());
        let outlines = |value: &str| {
            let mut full = FullText::new(ORIGIN, "acme", MAX_FULL_TEXT);
            let mut hostile = job(value, value);
            hostile.summary.business_unit_display_name = value.to_owned();
            hostile.summary.location.city = Some(value.to_owned());
            hostile.requirements[0].name = value.to_owned();
            hostile.requirements[0].description = value.to_owned();
            full.push(&hostile);
            let mut listed = listing(value);
            listed.organization_name = value.to_owned();
            listed.sites[0].display_name = value.to_owned();
            let organization = PublicOrganization {
                slug: "acme".to_owned(),
                name: value.to_owned(),
                changed_at: Timestamp::UNIX_EPOCH,
            };
            [
                outline(&full.finish(value)),
                outline(&organization_llms(ORIGIN, "acme", &listed)),
                outline(&llms(ORIGIN, &[organization])),
            ]
        };
        prop_assert_eq!(outlines(&value), outlines("plain"));
    }
}

#[test]
fn the_sitemap_lists_a_job_while_its_date_has_not_passed() {
    let mut listing = listing("Engineer");
    let until = Timestamp::from_second(100).unwrap();
    listing.jobs[0].valid_through = Some(until);
    let at = |second| {
        let now = Timestamp::from_second(second).unwrap();
        organization_sitemap(ORIGIN, "acme", &listing, now).contains("/jobs/")
    };
    assert!(at(99));
    assert!(!at(100));
}
