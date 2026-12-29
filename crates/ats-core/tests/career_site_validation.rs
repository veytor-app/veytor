//! Block document validation and injection vectors (spec §6.3).

use ats_core::career_site::document::{
    CareerSiteBlock, CareerSiteDocument, CareerSiteFontPair, CareerSiteRoleFilters,
    CareerSiteTheme, CareerSiteThemeMode,
};
use ats_core::career_site::validate::validate;
use proptest::prelude::*;
use serde_json::json;

fn document(headline: &str, logo_url: Option<&str>) -> CareerSiteDocument {
    CareerSiteDocument {
        version: 1,
        theme: CareerSiteTheme {
            theme_mode: CareerSiteThemeMode::Light,
            brand_primary_color: "#1A2B3C".into(),
            font_pair: CareerSiteFontPair::Veytor,
            logo_url: logo_url.map(Into::into),
            archetype: Default::default(),
            surface_style: Default::default(),
            corner_radius: Default::default(),
            density: Default::default(),
            hero_variant: Default::default(),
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
    invalid.version = 3;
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

/// One block of every type the validator accepts, each list at its minimum.
fn full_document() -> serde_json::Value {
    let feature = json!({ "title": "t", "description": "d", "icon": "star" });
    json!({
        "version": 1,
        "theme": {
            "theme_mode": "light",
            "brand_primary_color": "#1A2B3C",
            "font_pair": "veytor",
            "logo_url": null,
        },
        "blocks": [
            { "type": "hero", "headline": "h", "subheadline": "", "cta_label": "c" },
            { "type": "stats_strip", "items": [
                { "value": "v", "label": "l" }, { "value": "v", "label": "l" },
            ] },
            { "type": "culture_values", "title": "t", "items": [feature, feature] },
            { "type": "benefits_grid", "title": "t", "items": [feature, feature] },
            { "type": "team_testimonials", "title": "t", "items": [
                { "quote": "q", "author_name": "n", "author_role": "" },
            ] },
            { "type": "open_roles_board", "title": "t",
              "filters": { "country": true, "department": true } },
            { "type": "faq_accordion", "title": "t", "items": [
                { "question": "q", "answer": "a" },
            ] },
            { "type": "cta_banner", "headline": "h", "button_label": "b" },
            { "type": "hiring_process", "title": "t", "subtitle": "", "steps": [
                { "step_number": 1, "title": "t", "description": "d", "duration_hint": "" },
                { "step_number": 2, "title": "t", "description": "d", "duration_hint": "" },
            ] },
            { "type": "problem_spaces", "title": "t", "items": [feature, feature] },
            { "type": "work_model_highlight", "title": "t", "model_summary": "m",
              "highlights": [feature, feature] },
        ],
    })
}

fn codes_with(pointer: &str, value: serde_json::Value) -> Vec<(String, &'static str)> {
    let mut json = full_document();
    *json.pointer_mut(pointer).expect("a member of the document") = value;
    codes(&serde_json::from_value(json).expect("a well-formed document"))
}

#[test]
fn every_text_member_is_held_to_its_length_in_characters() {
    for (pointer, min, max) in [
        ("/blocks/0/headline", 1, 120),
        ("/blocks/0/subheadline", 0, 300),
        ("/blocks/0/cta_label", 1, 40),
        ("/blocks/1/items/1/value", 1, 16),
        ("/blocks/1/items/1/label", 1, 60),
        ("/blocks/2/title", 1, 80),
        ("/blocks/2/items/1/title", 1, 60),
        ("/blocks/2/items/1/description", 1, 300),
        ("/blocks/3/title", 1, 80),
        ("/blocks/3/items/1/title", 1, 60),
        ("/blocks/3/items/1/description", 1, 300),
        ("/blocks/4/title", 1, 80),
        ("/blocks/4/items/0/quote", 1, 500),
        ("/blocks/4/items/0/author_name", 1, 80),
        ("/blocks/4/items/0/author_role", 0, 80),
        ("/blocks/5/title", 1, 80),
        ("/blocks/6/title", 1, 80),
        ("/blocks/6/items/0/question", 1, 200),
        ("/blocks/6/items/0/answer", 1, 1000),
        ("/blocks/7/headline", 1, 120),
        ("/blocks/7/button_label", 1, 40),
        ("/blocks/8/title", 1, 80),
        ("/blocks/8/subtitle", 0, 300),
        ("/blocks/8/steps/1/title", 1, 60),
        ("/blocks/8/steps/1/description", 1, 300),
        ("/blocks/8/steps/1/duration_hint", 0, 40),
        ("/blocks/9/title", 1, 80),
        ("/blocks/9/items/1/title", 1, 60),
        ("/blocks/9/items/1/description", 1, 300),
        ("/blocks/10/title", 1, 80),
        ("/blocks/10/model_summary", 1, 300),
        ("/blocks/10/highlights/1/title", 1, 60),
        ("/blocks/10/highlights/1/description", 1, 300),
    ] {
        let refused = [(pointer.to_owned(), "career_site.length")];
        for allowed in [min, max] {
            // A two-byte character: the limits count characters, not bytes.
            assert_eq!(
                codes_with(pointer, json!("é".repeat(allowed))),
                [],
                "{pointer}"
            );
        }
        assert_eq!(
            codes_with(pointer, json!("é".repeat(max + 1))),
            refused,
            "{pointer}"
        );
        if min > 0 {
            assert_eq!(codes_with(pointer, json!("")), refused, "{pointer}");
        }
    }
}

#[test]
fn every_list_is_held_to_its_item_count() {
    for (pointer, min, max) in [
        ("/blocks/1/items", 2, 4),
        ("/blocks/2/items", 2, 6),
        ("/blocks/3/items", 2, 12),
        ("/blocks/4/items", 1, 6),
        ("/blocks/6/items", 1, 12),
        ("/blocks/9/items", 2, 6),
        ("/blocks/10/highlights", 2, 4),
    ] {
        let item = full_document()
            .pointer(&format!("{pointer}/0"))
            .expect("a first item")
            .clone();
        let of = |count| codes_with(pointer, json!(vec![item.clone(); count]));
        let refused = [(pointer.to_owned(), "career_site.item_count")];
        assert_eq!(of(min), [], "{pointer}");
        assert_eq!(of(max), [], "{pointer}");
        assert_eq!(of(min - 1), refused, "{pointer}");
        assert_eq!(of(max + 1), refused, "{pointer}");
    }
}

/// Every text member of [`full_document`], and whether it keeps line breaks.
const TEXT_MEMBERS: [(&str, bool); 33] = [
    ("/blocks/0/headline", false),
    ("/blocks/0/subheadline", false),
    ("/blocks/0/cta_label", false),
    ("/blocks/1/items/1/value", false),
    ("/blocks/1/items/1/label", false),
    ("/blocks/2/title", false),
    ("/blocks/2/items/1/title", false),
    ("/blocks/2/items/1/description", false),
    ("/blocks/3/title", false),
    ("/blocks/3/items/1/title", false),
    ("/blocks/3/items/1/description", false),
    ("/blocks/4/title", false),
    ("/blocks/4/items/0/quote", true),
    ("/blocks/4/items/0/author_name", false),
    ("/blocks/4/items/0/author_role", false),
    ("/blocks/5/title", false),
    ("/blocks/6/title", false),
    ("/blocks/6/items/0/question", false),
    ("/blocks/6/items/0/answer", true),
    ("/blocks/7/headline", false),
    ("/blocks/7/button_label", false),
    ("/blocks/8/title", false),
    ("/blocks/8/subtitle", false),
    ("/blocks/8/steps/1/title", false),
    ("/blocks/8/steps/1/description", false),
    ("/blocks/8/steps/1/duration_hint", false),
    ("/blocks/9/title", false),
    ("/blocks/9/items/1/title", false),
    ("/blocks/9/items/1/description", false),
    ("/blocks/10/title", false),
    ("/blocks/10/model_summary", false),
    ("/blocks/10/highlights/1/title", false),
    ("/blocks/10/highlights/1/description", false),
];

#[test]
fn only_quotes_and_answers_keep_line_breaks() {
    for (pointer, breaks) in TEXT_MEMBERS {
        let found = codes_with(pointer, json!("a\r\nb"));
        if breaks {
            assert_eq!(found, [], "{pointer}");
        } else {
            assert_eq!(
                found,
                [(pointer.to_owned(), "career_site.control_character")],
                "{pointer}"
            );
        }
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
    fn markup_and_script_schemes_are_refused_in_every_text_member(
        member in prop::sample::select(TEXT_MEMBERS.to_vec()),
        payload in prop::sample::select(vec!["<script", "</script>", "javascript:", "vbscript:"])
            .prop_flat_map(disguised),
        before in "[a-zA-Z ]{0,3}",
        after in "[a-zA-Z ]{0,3}",
    ) {
        let text = format!("{before}{payload}{after}");
        let found = codes_with(member.0, json!(text));
        prop_assert!(
            found.contains(&(member.0.to_owned(), "career_site.markup")),
            "{:?}: {:?}", member.0, found
        );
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
    fn allowed_text_in_every_block_is_accepted_and_survives_a_round_trip(
        // The shortest member holds 16 characters.
        texts in prop::collection::vec("[a-zA-Z0-9 .,!?'%=:-]{1,16}", TEXT_MEMBERS.len()),
    ) {
        let mut json = full_document();
        for ((pointer, _), text) in TEXT_MEMBERS.iter().zip(&texts) {
            prop_assume!(!text.to_lowercase().replace(' ', "").contains("script:"));
            *json.pointer_mut(pointer).expect("a member of the document") = json!(text);
        }
        let original: CareerSiteDocument = serde_json::from_value(json).expect("well-formed");
        prop_assert_eq!(codes(&original), []);
        let json = serde_json::to_string(&original).expect("serializable");
        let parsed: CareerSiteDocument = serde_json::from_str(&json).expect("parsable");
        prop_assert!(parsed == original);
    }
}

/// Hiring steps have their own count rule, and their numbers follow their order.
#[test]
fn hiring_steps_are_two_to_six_and_numbered_in_order() {
    let steps = |numbers: &[u8]| {
        json!(
            numbers
                .iter()
                .map(|n| json!({
                    "step_number": n, "title": "t", "description": "d", "duration_hint": "",
                }))
                .collect::<Vec<_>>()
        )
    };
    let found = |numbers: &[u8]| codes_with("/blocks/8/steps", steps(numbers));
    assert_eq!(found(&[1, 2, 3, 4, 5, 6]), []);
    let count = [("/blocks/8/steps".to_owned(), "career_site.item_count")];
    assert_eq!(found(&[1]), count);
    assert_eq!(found(&[1, 2, 3, 4, 5, 6, 7]), count);
    assert_eq!(
        found(&[1, 1]),
        [(
            "/blocks/8/steps/1/step_number".to_owned(),
            "career_site.step_number"
        )]
    );
}

#[test]
fn the_talent_pool_block_is_held_to_its_text_lengths() {
    let block = |headline: &str, description: &str, button_label: &str| {
        codes_with(
            "/blocks/7",
            json!({ "type": "talent_pool_cta", "headline": headline,
                    "description": description, "button_label": button_label }),
        )
    };
    assert_eq!(block("h", "d", "b"), []);
    assert_eq!(
        block(&"é".repeat(120), &"é".repeat(300), &"é".repeat(40)),
        []
    );
    for (found, member) in [
        (block("", "d", "b"), "headline"),
        (block("h", "", "b"), "description"),
        (block("h", "d", ""), "button_label"),
        (block(&"é".repeat(121), "d", "b"), "headline"),
        (block("h", &"é".repeat(301), "b"), "description"),
        (block("h", "d", &"é".repeat(41)), "button_label"),
    ] {
        let pointers: Vec<_> = found.into_iter().map(|(pointer, _)| pointer).collect();
        assert_eq!(pointers, [format!("/blocks/7/{member}")]);
    }
}

#[test]
fn a_version_1_document_reads_with_the_defaults_of_todays_look() {
    let document: CareerSiteDocument = serde_json::from_value(full_document()).unwrap();
    assert_eq!(document.version, 1);
    let read = serde_json::to_value(&document).unwrap();
    let mut expected = full_document();
    for (member, value) in [
        ("archetype", "editorial_minimal"),
        ("surface_style", "bordered"),
        ("corner_radius", "medium"),
        ("density", "balanced"),
        ("hero_variant", "editorial_centered"),
    ] {
        expected["theme"][member] = json!(value);
    }
    assert_eq!(read, expected);
    assert_eq!(codes(&document), []);
}

#[test]
fn new_members_stay_closed_and_versions_one_and_two_are_accepted() {
    for pointer in ["/theme", "/blocks/8", "/blocks/8/steps/0", "/blocks/10"] {
        let mut json = full_document();
        json.pointer_mut(pointer).unwrap()["extra"] = json!(1);
        assert!(
            serde_json::from_value::<CareerSiteDocument>(json).is_err(),
            "{pointer}"
        );
    }
    assert_eq!(codes_with("/version", json!(2)), []);
    for version in [0, 3] {
        assert_eq!(
            codes_with("/version", json!(version)),
            [("/version".to_owned(), "career_site.version")]
        );
    }
}

#[test]
fn the_model_must_choose_every_theme_member_and_is_offered_the_talent_pool() {
    let schema = ats_core::career_site::document::generation_schema().unwrap();
    let theme = &schema.value()["properties"]["theme"];
    for member in [
        "archetype",
        "surface_style",
        "corner_radius",
        "density",
        "hero_variant",
    ] {
        assert!(
            theme["required"]
                .as_array()
                .unwrap()
                .contains(&json!(member)),
            "{member}"
        );
    }
    let text = schema.value().to_string();
    assert!(text.contains("talent_pool_cta"));
    assert!(text.contains("work_model_highlight"));
}
