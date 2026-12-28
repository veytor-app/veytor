//! The mapping that the header synonyms suggest (migration importer spec §6.2).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use super::reader::Column;
use crate::country_packs::{CountryPack, CountryPackRegistry};

macro_rules! targets {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        /// A field a column can be mapped to.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum Target {
            $(#[serde(rename = $name)] $variant),+
        }

        impl Target {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $($name => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

targets! {
    FullName => "full_name",
    FirstName => "first_name",
    LastName => "last_name",
    Email => "email",
    Phone => "phone",
    CountryCode => "country_code",
    Locale => "locale",
    TaxId => "tax_id",
    LinkedinUrl => "linkedin_url",
    LastActivityOn => "last_activity_on",
    Job => "job",
    Stage => "stage",
}

/// Trimmed, without case and accents.
fn fold(header: &str) -> String {
    header
        .trim()
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The generic pack is last in the registry.
fn generic_pack() -> &'static dyn CountryPack {
    CountryPackRegistry::packs()[CountryPackRegistry::packs().len() - 1]
}

/// Target to column index, from the headers of the generic pack and of the unit's `pack`. A
/// header that matches two targets is not suggested, the first column of a target wins, and a
/// full name rules out a first and a last name.
pub fn suggest(columns: &[Column], pack: &dyn CountryPack) -> BTreeMap<Target, usize> {
    let mut synonyms: BTreeMap<String, BTreeSet<Target>> = BTreeMap::new();
    for text in [generic_pack().header_synonyms(), pack.header_synonyms()] {
        for (target, header) in entries(text) {
            synonyms.entry(fold(header)).or_default().insert(target);
        }
    }
    let mut suggested = BTreeMap::new();
    for (index, column) in columns.iter().enumerate() {
        if let Some(targets) = synonyms.get(&fold(&column.label))
            && targets.len() == 1
            && let Some(target) = targets.first()
        {
            suggested.entry(*target).or_insert(index);
        }
    }
    if suggested.contains_key(&Target::FullName) {
        suggested.remove(&Target::FirstName);
        suggested.remove(&Target::LastName);
    }
    suggested
}

fn entries(text: &'static str) -> impl Iterator<Item = (Target, &'static str)> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.split_once('\t')
                .and_then(|(target, header)| Some((Target::parse(target)?, header)))
                .unwrap_or_else(|| panic!("header_synonyms.tsv: malformed line {line:?}"))
        })
}
