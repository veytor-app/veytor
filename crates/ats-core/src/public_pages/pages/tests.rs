use super::*;
use crate::ids::JobId;
use crate::jobs::public::{PublicLocation, PublicRequirement};

#[test]
fn an_excerpt_is_one_line_without_list_markers() {
    assert_eq!(
        excerpt("  Care for people.\r\n\r\n- Days\n- Nights ").as_deref(),
        Some("Care for people. Days Nights")
    );
    assert_eq!(excerpt(" \n "), None);
}

#[test]
fn a_long_excerpt_is_cut_at_the_last_word_that_fits() {
    let long = format!("{} bbbbbbbbbbbb cc", "a".repeat(150));
    assert_eq!(excerpt(&long), Some("a".repeat(150)));
}

#[test]
fn a_word_that_ends_at_the_limit_stays() {
    let exact = format!("{} bbbb cc", "a".repeat(155));
    assert_eq!(excerpt(&exact), Some(format!("{} bbbb", "a".repeat(155))));
}

#[test]
fn an_excerpt_counts_characters_and_cuts_a_single_long_word() {
    assert_eq!(excerpt(&"😀".repeat(200)), Some("😀".repeat(160)));
}

#[test]
fn every_language_has_every_text() {
    for language in [JobLanguage::EnUs, JobLanguage::PtBr] {
        let texts = texts(language);
        for kind in ["onsite", "hybrid", "remote"] {
            assert!(texts.workplace_types.contains_key(kind), "{kind}");
        }
        for period in ["year", "month", "week", "day", "hour"] {
            assert!(texts.periods.contains_key(period), "{period}");
        }
    }
}

const HOSTILE: &str = "\"'></title></script><img src=x onerror=alert(1)>&";

fn hostile_job() -> PublicJob {
    PublicJob {
        form_revision: String::new(),
        summary: PublicJobSummary {
            id: JobId::from_uuid(uuid::Uuid::nil()),
            title: HOSTILE.to_owned(),
            language: JobLanguage::PtBr,
            business_unit_display_name: HOSTILE.to_owned(),
            location: PublicLocation {
                country_code: "BR".to_owned(),
                subdivision_code: Some("BR-SP".to_owned()),
                city: Some(HOSTILE.to_owned()),
            },
            workplace_type: WorkplaceType::Onsite,
            contract_type: None,
            salary: None,
            department: Some(HOSTILE.to_owned()),
            career_site_slug: None,
            opened_at: jiff::Timestamp::UNIX_EPOCH,
        },
        organization_slug: "acme".to_owned(),
        logo_url: Some(format!("https://cdn.example.com/{HOSTILE}")),
        description: HOSTILE.to_owned(),
        requirements: vec![PublicRequirement {
            name: HOSTILE.to_owned(),
            description: HOSTILE.to_owned(),
            must_have: false,
        }],
    }
}

#[test]
fn no_stored_value_of_a_job_becomes_markup() {
    let page = job_page(&hostile_job(), Some("https://ats.example.com"));
    let html = super::super::shell::Shell::plain().render(&page.head, &page.content);

    assert!(!html.contains("<img"), "{html}");
    assert_eq!(html.matches("</title>").count(), 1);
    assert_eq!(html.matches("</script>").count(), 1);
    assert!(html.contains("Requisitos"));
    assert!(html.contains("Desejável"));
}

#[test]
fn a_job_page_without_a_public_origin_has_no_posting_and_no_canonical_link() {
    let page = job_page(&hostile_job(), None);

    assert!(!page.content.contains("ld+json"));
    assert_eq!(page.head.canonical, None);
}

#[test]
fn a_closed_page_links_to_the_open_jobs_only_when_there_is_something() {
    let linked = closed_page(JobLanguage::EnUs, Some("acme"));
    let alone = closed_page(JobLanguage::EnUs, None);

    assert!(
        linked
            .content
            .contains(r#"<a href="/careers/acme">See the open jobs</a>"#)
    );
    assert!(!alone.content.contains("<a "));
    assert!(!linked.content.contains("<script"));
}
