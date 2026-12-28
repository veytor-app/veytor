use super::*;
use crate::career_site::document::{CareerSiteDocument, DOCUMENT_VERSION};
use crate::career_site::validate::validate;

const LANGUAGES: [JobLanguage; 2] = [JobLanguage::EnUs, JobLanguage::PtBr];

fn all(language: JobLanguage) -> Vec<CareerSiteInspiration> {
    IndustryVertical::ALL
        .into_iter()
        .flat_map(|vertical| {
            let presets = for_vertical(vertical, language);
            assert_eq!(presets.len(), 3, "{}", vertical.as_str());
            presets
        })
        .collect()
}

#[test]
fn every_preset_is_a_valid_document_with_accessible_colors() {
    for language in LANGUAGES {
        for preset in all(language) {
            let document = CareerSiteDocument {
                version: DOCUMENT_VERSION,
                theme: preset.default_theme.clone(),
                blocks: preset.skeleton_blocks.clone(),
            };
            if let Err(violations) = validate(&document) {
                let found: Vec<_> = violations
                    .iter()
                    .map(|v| format!("{} {}", v.pointer, v.code))
                    .collect();
                panic!("{}: {found:?}", preset.id);
            }
            let palette = preset.palette().expect("a color");
            assert!(!palette.adjusted, "{} fails WCAG AA", preset.id);
            assert_eq!(preset.default_theme.archetype, preset.archetype);
        }
    }
}

#[test]
fn no_preset_offers_the_talent_pool() {
    for preset in all(JobLanguage::EnUs) {
        assert!(
            !preset
                .skeleton_blocks
                .iter()
                .any(|block| matches!(block, CareerSiteBlock::TalentPoolCta { .. })),
            "{}",
            preset.id
        );
    }
}

#[test]
fn no_reference_brand_is_in_a_text_of_any_preset() {
    let brands: Vec<String> = all(JobLanguage::EnUs)
        .into_iter()
        .flat_map(|preset| preset.reference_brands)
        .collect();
    for language in LANGUAGES {
        for preset in all(language) {
            let words = format!(
                "{} {} {}",
                preset.name,
                preset.why_it_converts,
                serde_json::to_string(&preset.skeleton_blocks).unwrap()
            );
            let words: Vec<&str> = words.split(|c: char| !c.is_alphanumeric()).collect();
            let words = format!(" {} ", words.join(" "));
            for brand in &brands {
                assert!(
                    !words.contains(&format!(" {brand} ")),
                    "{}: {brand}",
                    preset.id
                );
            }
        }
    }
}

#[test]
fn a_preset_is_found_by_its_id_only() {
    let preset = find("healthcare.b2b_transparent", JobLanguage::PtBr).expect("a preset");
    assert_eq!(preset.id, "healthcare.b2b_transparent");
    assert!(find("healthcare", JobLanguage::EnUs).is_none());
}
