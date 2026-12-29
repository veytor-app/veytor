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

/// A preset with a closing banner offers the pool right after the open roles, so each
/// vertical has one that does.
#[test]
fn the_presets_with_a_closing_banner_offer_the_talent_pool_after_the_open_roles() {
    for language in LANGUAGES {
        for preset in all(language) {
            let blocks = &preset.skeleton_blocks;
            let pools: Vec<usize> = (0..blocks.len())
                .filter(|&at| matches!(blocks[at], CareerSiteBlock::TalentPoolCta { .. }))
                .collect();
            if blocks
                .iter()
                .any(|block| matches!(block, CareerSiteBlock::CtaBanner { .. }))
            {
                assert_eq!(pools.len(), 1, "{}", preset.id);
                assert!(
                    matches!(blocks[pools[0] - 1], CareerSiteBlock::OpenRolesBoard { .. }),
                    "{}",
                    preset.id
                );
            } else {
                assert!(pools.is_empty(), "{}", preset.id);
            }
        }
    }
    for vertical in IndustryVertical::ALL {
        assert!(
            for_vertical(vertical, JobLanguage::EnUs)
                .iter()
                .flat_map(|preset| &preset.skeleton_blocks)
                .any(|block| matches!(block, CareerSiteBlock::TalentPoolCta { .. })),
            "{}",
            vertical.as_str()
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
