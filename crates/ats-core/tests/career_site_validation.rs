//! Block document validation and injection vectors (spec §6.3).

use ats_core::career_site::document::{
    CareerSiteBlock, CareerSiteDocument, CareerSiteFontPair, CareerSiteRoleFilters,
    CareerSiteTheme, CareerSiteThemeMode,
};
use ats_core::career_site::validate::validate;
use proptest::prelude::*;

fn document(headline: &str, logo_url: Option<&str>) -> CareerSiteDocument {
    CareerSiteDocument {
        version: 1,
        theme: CareerSiteTheme {
            theme_mode: CareerSiteThemeMode::Light,
            brand_primary_color: "#1A2B3C".into(),
            font_pair: CareerSiteFontPair::Veytor,
            logo_url: logo_url.map(Into::into),
        },
        blocks: vec![
            CareerSiteBlock::Hero {
                id: None,
                headline: headline.into(),
                subheadline: String::new(),
                cta_label: "See roles".into(),
            },
            CareerSiteBlock::OpenRolesBoard {
                id: None,
                title: "Open roles".into(),
                filters: CareerSiteRoleFilters {
                    country: true,
                    department: true,
                },
            },
        ],
    }
}

fn codes(document: &CareerSiteDocument) -> Vec<(String, &'static str)> {
    validate(document)
        .err()
        .unwrap_or_default()
        .into_iter()
        .map(|violation| (violation.pointer, violation.code))
        .collect()
}

#[test]
fn plain_text_and_logo_urls_that_resemble_attributes_are_accepted() {
    for text in [
        "Your data: safe with us",
        "Metadata: team size",
        "Mission one = people first",
        "Commission=20%",
        "onload=",
    ] {
        assert_eq!(codes(&document(text, None)), [], "{text}");
    }
    for url in [
        "https://cdn.example.com/brand/logo.png?v=2",
        "https://example.com/data/logo.png",
    ] {
        assert_eq!(codes(&document("Join us", Some(url))), [], "{url}");
    }
}

#[test]
fn every_violation_is_returned_with_its_pointer_and_code() {
    let mut invalid = document("<b>", Some("http://example.com/logo.png"));
    invalid.version = 2;
    invalid.theme.brand_primary_color = "red".into();
    invalid.blocks.pop();

    assert_eq!(
        codes(&invalid),
        [
            ("/version".to_owned(), "career_site.version"),
            ("/theme/brand_primary_color".to_owned(), "career_site.color"),
            ("/theme/logo_url".to_owned(), "career_site.logo_url"),
            ("/blocks".to_owned(), "career_site.block_count"),
            ("/blocks/0/headline".to_owned(), "career_site.markup"),
            ("/blocks".to_owned(), "career_site.missing_open_roles_board"),
        ]
    );
}

#[test]
fn a_repeated_block_type_is_rejected() {
    let mut repeated = document("Join us", None);
    repeated.blocks.push(repeated.blocks[0].clone());

    assert_eq!(
        codes(&repeated),
        [("/blocks/2/type".to_owned(), "career_site.duplicate_block")]
    );
}

#[test]
fn a_logo_url_with_user_information_or_too_long_is_rejected() {
    let long = format!("https://example.com/{}", "a".repeat(2048));
    for url in ["https://user:secret@example.com/logo.png", long.as_str()] {
        assert_eq!(
            codes(&document("Join us", Some(url))),
            [("/theme/logo_url".to_owned(), "career_site.logo_url")]
        );
    }
}

/// `needle` in any case, with whitespace, control characters or NUL between its characters.
fn disguised(needle: &'static str) -> impl Strategy<Value = String> {
    let gap = prop::sample::select(vec!["", " ", "\t", "\n", "\r", "\0"]);
    prop::collection::vec((any::<bool>(), gap), needle.len()).prop_map(move |choices| {
        needle
            .chars()
            .zip(choices)
            .map(|(c, (upper, gap))| {
                let c = if upper { c.to_ascii_uppercase() } else { c };
                format!("{c}{gap}")
            })
            .collect()
    })
}

proptest! {
    #[test]
    fn markup_and_script_schemes_are_refused_in_text(
        payload in prop::sample::select(vec!["<script", "</script>", "javascript:", "vbscript:"])
            .prop_flat_map(disguised),
        before in "[a-zA-Z ]{0,20}",
        after in "[a-zA-Z ]{0,20}",
    ) {
        let text = format!("{before}{payload}{after}");
        prop_assert!(validate(&document(&text, None)).is_err());
    }

    #[test]
    fn scripts_and_handlers_are_refused_in_the_logo_url(
        payload in prop::sample::select(
            vec!["javascript:", "vbscript:", "data:", "onerror=", "onload ="],
        )
        .prop_flat_map(disguised),
    ) {
        let url = format!("https://example.com/logo.png?next={payload}");
        prop_assert!(validate(&document("Join us", Some(&url))).is_err());
    }

    #[test]
    fn allowed_text_is_accepted_and_survives_a_round_trip(
        headline in "[a-zA-Z0-9 .,!?'%=:-]{1,120}",
    ) {
        prop_assume!(!headline.to_lowercase().replace(' ', "").contains("script:"));
        let original = document(&headline, None);
        prop_assert!(validate(&original).is_ok());
        let json = serde_json::to_string(&original).expect("serializable");
        let parsed: CareerSiteDocument = serde_json::from_str(&json).expect("parsable");
        prop_assert!(parsed == original);
    }
}
