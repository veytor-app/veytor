//! The inspiration catalogue (career builder v2 spec §6): three presets for each vertical, each
//! a theme and a skeleton of blocks the user edits. The data is in `inspirations/` and the texts
//! in the country packs. Reference brands are plain text for the gallery card: they are in no
//! skeleton text and never reach the model.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Serialize;
use serde::de::DeserializeOwned;
use utoipa::ToSchema;

use super::document::{
    CareerSiteArchetype, CareerSiteBlock, CareerSiteFeature, CareerSiteHiringStep,
    CareerSiteQuestion, CareerSiteRoleFilters, CareerSiteTheme,
};
use super::theme::{CareerSitePalette, resolve};
use crate::business_units::IndustryVertical;
use crate::jobs::JobLanguage;

const PRESETS: &str = include_str!("inspirations/presets.tsv");
const ICONS: &str = include_str!("inspirations/icons.tsv");

/// One preset in one language.
#[derive(Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct CareerSiteInspiration {
    /// `<vertical>.<archetype>`.
    pub id: String,
    pub name: String,
    /// Brands whose style inspired the preset. Plain text: no partnership is claimed.
    pub reference_brands: Vec<String>,
    pub why_it_converts: String,
    pub archetype: CareerSiteArchetype,
    pub default_theme: CareerSiteTheme,
    /// Placeholders the user edits, in order, without IDs.
    pub skeleton_blocks: Vec<CareerSiteBlock>,
}

impl CareerSiteInspiration {
    /// The colors of the default theme, as a revision shows its own.
    pub fn palette(&self) -> Option<CareerSitePalette> {
        resolve(
            &self.default_theme.brand_primary_color,
            self.default_theme.theme_mode,
        )
    }
}

/// The three presets of `vertical`, in catalogue order.
pub fn for_vertical(
    vertical: IndustryVertical,
    language: JobLanguage,
) -> Vec<CareerSiteInspiration> {
    rows()
        .filter(|row| row[1] == vertical.as_str())
        .map(|row| build(&row, language))
        .collect()
}

/// The preset with `id`, or `None`.
pub fn find(id: &str, language: JobLanguage) -> Option<CareerSiteInspiration> {
    rows()
        .find(|row| row[0] == id)
        .map(|row| build(&row, language))
}

fn rows() -> impl Iterator<Item = Vec<&'static str>> {
    lines(PRESETS).map(|line| line.split('\t').collect())
}

fn lines(data: &'static str) -> impl Iterator<Item = &'static str> {
    data.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

fn pairs(data: &'static str) -> HashMap<&'static str, &'static str> {
    lines(data)
        .filter_map(|line| line.split_once('\t'))
        .collect()
}

/// A value of the data files. The tests build every preset in every language, so a wrong or
/// missing value does not reach a release.
fn value<T: DeserializeOwned>(name: &str) -> T {
    serde_json::from_value(name.into()).expect("the catalogue names a known value")
}

struct Catalogue<'a> {
    vertical: &'a str,
    texts: &'static HashMap<&'static str, &'static str>,
}

impl Catalogue<'_> {
    fn text(&self, key: &str) -> String {
        self.texts
            .get(key)
            .copied()
            .expect("the catalogue has every text")
            .to_owned()
    }

    /// The text of the vertical.
    fn own(&self, key: &str) -> String {
        self.text(&format!("{}.{key}", self.vertical))
    }

    /// The first `count` items of a section of the vertical.
    fn features(&self, section: &str, count: u8) -> Vec<CareerSiteFeature> {
        static ICON: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| pairs(ICONS));
        (1..=count)
            .map(|at| {
                let key = format!("{}.{section}.{at}", self.vertical);
                CareerSiteFeature {
                    title: self.text(&format!("{key}.title")),
                    description: self.text(&format!("{key}.description")),
                    icon: value(ICON.get(key.as_str()).expect("every item has an icon")),
                }
            })
            .collect()
    }

    fn block(&self, preset: &str, kind: &str) -> CareerSiteBlock {
        let id = None;
        match kind {
            "hero" => CareerSiteBlock::Hero {
                id,
                headline: self.text(&format!("{preset}.hero.headline")),
                subheadline: self.text(&format!("{preset}.hero.subheadline")),
                cta_label: self.text(&format!("{preset}.hero.cta_label")),
            },
            "culture_values" => CareerSiteBlock::CultureValues {
                id,
                title: self.own("culture.title"),
                items: self.features("culture", 3),
            },
            "benefits_grid" => CareerSiteBlock::BenefitsGrid {
                id,
                title: self.own("benefits.title"),
                items: self.features("benefits", 3),
            },
            "problem_spaces" => CareerSiteBlock::ProblemSpaces {
                id,
                title: self.own("problems.title"),
                items: self.features("problems", 2),
            },
            "work_model_highlight" => CareerSiteBlock::WorkModelHighlight {
                id,
                title: self.own("work.title"),
                model_summary: self.own("work.model_summary"),
                highlights: self.features("work", 2),
            },
            "hiring_process" => CareerSiteBlock::HiringProcess {
                id,
                title: self.text("shared.hiring.title"),
                subtitle: self.text("shared.hiring.subtitle"),
                steps: (1..=3)
                    .map(|step_number| {
                        let key = format!("shared.hiring.{step_number}");
                        CareerSiteHiringStep {
                            step_number,
                            title: self.text(&format!("{key}.title")),
                            description: self.text(&format!("{key}.description")),
                            duration_hint: self.text(&format!("{key}.duration_hint")),
                        }
                    })
                    .collect(),
            },
            "open_roles_board" => CareerSiteBlock::OpenRolesBoard {
                id,
                title: self.text("shared.roles.title"),
                filters: CareerSiteRoleFilters {
                    country: true,
                    department: true,
                },
            },
            "faq_accordion" => CareerSiteBlock::FaqAccordion {
                id,
                title: self.text("shared.faq.title"),
                items: (1..=2)
                    .map(|at| CareerSiteQuestion {
                        question: self.text(&format!("shared.faq.{at}.question")),
                        answer: self.text(&format!("shared.faq.{at}.answer")),
                    })
                    .collect(),
            },
            "talent_pool_cta" => CareerSiteBlock::TalentPoolCta {
                id,
                headline: self.text("shared.talent_pool.headline"),
                description: self.text("shared.talent_pool.description"),
                button_label: self.text("shared.talent_pool.button_label"),
            },
            "cta_banner" => CareerSiteBlock::CtaBanner {
                id,
                headline: self.text("shared.cta.headline"),
                button_label: self.text("shared.cta.button_label"),
            },
            other => unreachable!("the catalogue has no skeleton for the block {other}"),
        }
    }
}

fn build(row: &[&'static str], language: JobLanguage) -> CareerSiteInspiration {
    static EN_US: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| {
        pairs(include_str!(
            "../country_packs/generic/career_site/inspirations.en-US.tsv"
        ))
    });
    static PT_BR: LazyLock<HashMap<&str, &str>> = LazyLock::new(|| {
        pairs(include_str!(
            "../country_packs/br/career_site/inspirations.pt-BR.tsv"
        ))
    });
    let [
        id,
        vertical,
        archetype,
        brands,
        theme_mode,
        color,
        font,
        surface,
        radius,
        density,
        hero,
        blocks,
    ] = row
    else {
        unreachable!("a preset has twelve columns");
    };
    let catalogue = Catalogue {
        vertical,
        texts: match language {
            JobLanguage::EnUs => &EN_US,
            JobLanguage::PtBr => &PT_BR,
        },
    };
    let archetype: CareerSiteArchetype = value(archetype);
    CareerSiteInspiration {
        id: (*id).to_owned(),
        name: catalogue.text(&format!("{id}.name")),
        reference_brands: brands.split(';').map(str::to_owned).collect(),
        why_it_converts: catalogue.text(&format!("{id}.why_it_converts")),
        archetype,
        default_theme: CareerSiteTheme {
            theme_mode: value(theme_mode),
            brand_primary_color: (*color).to_owned(),
            font_pair: value(font),
            logo_url: None,
            archetype,
            surface_style: value(surface),
            corner_radius: value(radius),
            density: value(density),
            hero_variant: value(hero),
        },
        skeleton_blocks: blocks
            .split(',')
            .map(|kind| catalogue.block(id, kind))
            .collect(),
    }
}

#[cfg(test)]
mod tests;
