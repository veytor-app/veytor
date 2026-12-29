use serde_json::json;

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
        postal_code: None,
        valid_through: None,
        website_url: None,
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
    let page = job_page(
        &hostile_job(),
        Some("https://ats.example.com"),
        jiff::Timestamp::UNIX_EPOCH,
    );
    let html = super::super::shell::Shell::plain().render(&page.head, &page.content);

    assert!(!html.contains("<img"), "{html}");
    assert_eq!(html.matches("</title>").count(), 1);
    assert_eq!(html.matches("</script>").count(), 1);
    // The one body the posting and the feed show too.
    assert!(html.contains(&job_body_html(&hostile_job())));
}

#[test]
fn a_job_page_without_a_public_origin_has_no_posting_and_no_canonical_link() {
    let page = job_page(&hostile_job(), None, jiff::Timestamp::UNIX_EPOCH);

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

#[test]
fn the_server_page_holds_the_text_of_every_new_block() {
    let feature = |title: &str| json!({ "title": title, "description": format!("{title} text"), "icon": "rocket" });
    let step = |number: u8, title: &str| {
        json!({ "step_number": number, "title": title,
                "description": format!("{title} text"), "duration_hint": "30 minutes" })
    };
    let document = json!({
        "version": 2,
        "theme": { "theme_mode": "light", "brand_primary_color": "#1F6FEB",
                   "font_pair": "veytor", "logo_url": null },
        "blocks": [
            { "type": "hiring_process", "title": "How we hire", "subtitle": "Two steps",
              "steps": [step(1, "<Call>"), step(2, "Pairing")] },
            { "type": "problem_spaces", "title": "Problems",
              "items": [feature("Routing"), feature("Billing")] },
            { "type": "talent_pool_cta", "headline": "Stay in touch",
              "description": "We write when a role fits.", "button_label": "Join" },
            { "type": "work_model_highlight", "title": "How we work",
              "model_summary": "Mostly remote",
              "highlights": [feature("Async"), feature("Offsites")] },
        ],
    });
    let site = PublicSite {
        career_site_slug: "cloud".to_owned(),
        display_name: "Acme Cloud".to_owned(),
        language: JobLanguage::EnUs,
        document: serde_json::from_value(document).unwrap(),
        published_at: jiff::Timestamp::UNIX_EPOCH,
    };
    let html = site_page("acme", &site, &[], None).content;
    for text in [
        "How we hire",
        "Two steps",
        "&lt;Call&gt;",
        "Pairing text",
        "30 minutes",
        "Problems",
        "Billing text",
        "Stay in touch",
        "We write when a role fits.",
        "How we work",
        "Mostly remote",
        "Offsites text",
    ] {
        assert!(html.contains(text), "{text}: {html}");
    }
}

#[test]
fn the_server_page_links_to_the_talent_pool_form() {
    let document = json!({
        "version": 2,
        "theme": { "theme_mode": "light", "brand_primary_color": "#1F6FEB",
                   "font_pair": "veytor", "logo_url": null },
        "blocks": [
            { "type": "talent_pool_cta", "headline": "Stay in touch",
              "description": "We write when a role fits.",
              "button_label": "<b>Join</b> & stay" },
        ],
    });
    let site = PublicSite {
        career_site_slug: "cloud".to_owned(),
        display_name: "Acme Cloud".to_owned(),
        language: JobLanguage::EnUs,
        document: serde_json::from_value(document).unwrap(),
        published_at: jiff::Timestamp::UNIX_EPOCH,
    };
    let html = site_page("acme", &site, &[], None).content;
    let link = r#"<p><a href="/careers/acme/cloud/talent-pool">&lt;b&gt;Join&lt;/b&gt; &amp; stay</a></p>"#;
    assert!(html.contains(link), "{html}");
}
