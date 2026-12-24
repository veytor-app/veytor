//! The offer letter and the canonical offer snapshot (offers spec §7.5). Every country rule comes
//! from the pack files; nothing here holds non-English text.

use std::collections::BTreeMap;

use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::country_packs::{CountryCode, CountryPackRegistry, Currency};
use crate::jobs::{JobLanguage, SalaryPeriod, WorkplaceType};

macro_rules! pack_file {
    ($path:literal) => {
        include_str!(concat!("../country_packs/", $path))
    };
}

/// The default letter of jobs of `country`, in `language`.
fn template(country: CountryCode, language: JobLanguage) -> &'static str {
    let pack = CountryPackRegistry::for_country(country).id();
    match (pack.as_str(), language) {
        ("us", JobLanguage::EnUs) => pack_file!("us/offers/letter.en-US.txt"),
        ("us", JobLanguage::PtBr) => pack_file!("us/offers/letter.pt-BR.txt"),
        ("eu", JobLanguage::EnUs) => pack_file!("eu/offers/letter.en-US.txt"),
        ("eu", JobLanguage::PtBr) => pack_file!("eu/offers/letter.pt-BR.txt"),
        ("br", JobLanguage::EnUs) => pack_file!("br/offers/letter.en-US.txt"),
        ("br", JobLanguage::PtBr) => pack_file!("br/offers/letter.pt-BR.txt"),
        (_, JobLanguage::EnUs) => pack_file!("generic/offers/letter.en-US.txt"),
        (_, JobLanguage::PtBr) => pack_file!("generic/offers/letter.pt-BR.txt"),
    }
}

fn table(file: &'static str) -> BTreeMap<&'static str, &'static str> {
    file.lines()
        .filter_map(|line| line.split_once('\t'))
        .collect()
}

fn format_rules(language: JobLanguage) -> BTreeMap<&'static str, &'static str> {
    table(match language {
        JobLanguage::EnUs => pack_file!("generic/offers/format.en-US.tsv"),
        JobLanguage::PtBr => pack_file!("br/offers/format.pt-BR.tsv"),
    })
}

/// The label of a contract type of the pack of `country`, in the job's language.
pub fn contract_label(country: CountryCode, id: &str, language: JobLanguage) -> Option<String> {
    let english = CountryPackRegistry::contract_types(country)
        .iter()
        .find(|contract| contract.id == id)?
        .label;
    if language == JobLanguage::EnUs {
        return Some(english.to_owned());
    }
    let file = match CountryPackRegistry::for_country(country).id().as_str() {
        "us" => pack_file!("us/offers/contracts.pt-BR.tsv"),
        "eu" => pack_file!("eu/offers/contracts.pt-BR.tsv"),
        "br" => pack_file!("br/offers/contracts.pt-BR.tsv"),
        _ => pack_file!("generic/offers/contracts.pt-BR.tsv"),
    };
    table(file).get(id).map(|label| (*label).to_owned())
}

fn rule(rules: &BTreeMap<&'static str, &'static str>, key: &str) -> &'static str {
    // The committed files hold every key: the test vectors render each one.
    rules.get(key).copied().unwrap_or_default()
}

/// An amount in minor units with the currency's ISO 4217 exponent, such as `USD 120,000.00`.
pub fn format_money(amount: i64, currency: Currency, language: JobLanguage) -> String {
    let rules = format_rules(language);
    let exponent = u32::from(currency.minor_unit_exponent());
    let unit = 10_i64.pow(exponent);
    let digits = (amount / unit).to_string();
    let mut whole = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            whole.push_str(rule(&rules, "thousands"));
        }
        whole.push(digit);
    }
    if exponent > 0 {
        whole.push_str(rule(&rules, "decimal"));
        whole.push_str(&format!(
            "{:0width$}",
            amount % unit,
            width = exponent as usize
        ));
    }
    rule(&rules, "money")
        .replace("{currency}", currency.as_str())
        .replace("{amount}", &whole)
}

pub fn format_pay(
    amount: i64,
    currency: Currency,
    period: SalaryPeriod,
    language: JobLanguage,
) -> String {
    let rules = format_rules(language);
    rule(&rules, "pay")
        .replace("{money}", &format_money(amount, currency, language))
        .replace(
            "{period}",
            rule(&rules, &format!("period.{}", period.as_str())),
        )
}

pub fn format_date(date: Date, language: JobLanguage) -> String {
    let rules = format_rules(language);
    rule(&rules, "date")
        .replace("{month}", rule(&rules, &format!("month.{}", date.month())))
        .replace("{day}", &date.day().to_string())
        .replace("{year}", &date.year().to_string())
}

/// `City, SUB, CC (Hybrid)`, without the parts the job does not name.
pub fn format_location(
    country: CountryCode,
    subdivision: Option<&str>,
    city: Option<&str>,
    workplace: WorkplaceType,
    language: JobLanguage,
) -> String {
    let rules = format_rules(language);
    let place: Vec<&str> = [city, subdivision, Some(country.as_str())]
        .into_iter()
        .flatten()
        .collect();
    format!(
        "{} ({})",
        place.join(", "),
        rule(&rules, &format!("workplace.{}", workplace.as_str()))
    )
}

/// The placeholders of a letter.
pub const PLACEHOLDERS: [&str; 11] = [
    "candidate_name",
    "job_title",
    "organization_name",
    "business_unit_name",
    "start_date",
    "contract_type",
    "work_location",
    "base_salary",
    "sign_on_bonus",
    "variable_pay_target",
    "additional_terms",
];

/// The pack's default letter for an offer that sets the optional terms in `set`: a line tagged
/// `[term]` stays only when the offer sets that term.
pub fn default_letter(country: CountryCode, language: JobLanguage, set: &[&str]) -> String {
    let mut out = String::new();
    let mut blank = false;
    for line in template(country, language).lines() {
        let line = match line.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
            Some((term, rest)) if set.contains(&term) => rest,
            Some(_) => continue,
            None => line,
        };
        // A dropped paragraph leaves no double blank line.
        if line.is_empty() && blank {
            continue;
        }
        blank = line.is_empty();
        out.push_str(line);
        out.push('\n');
    }
    out
}

enum Part<'a> {
    Text(&'a str),
    Placeholder(&'a str),
    /// A brace that starts neither `{{`, `}}`, nor a known placeholder.
    Unknown,
}

fn parts(body: &str) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let mut rest = body;
    while let Some(at) = rest.find(['{', '}']) {
        parts.push(Part::Text(&rest[..at]));
        let tail = &rest[at..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            parts.push(Part::Text(&tail[..1]));
            rest = &tail[2..];
            continue;
        }
        let name = tail
            .strip_prefix('{')
            .and_then(|inner| inner.split_once('}'))
            .map(|(name, _)| name)
            .filter(|name| PLACEHOLDERS.contains(name));
        if let Some(name) = name {
            parts.push(Part::Placeholder(name));
            rest = &tail[name.len() + 2..];
        } else {
            parts.push(Part::Unknown);
            rest = &tail[1..];
        }
    }
    parts.push(Part::Text(rest));
    parts
}

/// Whether every brace of `body` is a known placeholder or an escaped brace.
pub fn placeholders_are_known(body: &str) -> bool {
    !parts(body).iter().any(|part| matches!(part, Part::Unknown))
}

/// Whether `body` shows the placeholder `name`.
pub fn shows(body: &str, name: &str) -> bool {
    parts(body)
        .iter()
        .any(|part| matches!(part, Part::Placeholder(found) if *found == name))
}

/// Fills every placeholder once; a value is inserted as it is and never expanded again. `Err`
/// names the placeholders without a value.
pub fn render(body: &str, values: &BTreeMap<&str, String>) -> Result<String, Vec<&'static str>> {
    let mut out = String::new();
    let mut missing = Vec::new();
    for part in parts(body) {
        match part {
            Part::Text(text) => out.push_str(text),
            Part::Placeholder(name) => match values.get(name) {
                Some(value) => out.push_str(value),
                None => missing.extend(PLACEHOLDERS.into_iter().find(|known| *known == name)),
            },
            Part::Unknown => {}
        }
    }
    missing.sort_unstable();
    missing.dedup();
    if missing.is_empty() {
        Ok(out)
    } else {
        Err(missing)
    }
}

/// The displayed terms frozen at submission. The fields are declared in the order of their names,
/// which is the order RFC 8785 requires.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terms {
    #[serde(default)]
    pub additional_terms: String,
    pub base_salary_cents: i64,
    pub contract_type: String,
    pub contract_type_label: String,
    pub currency: String,
    pub salary_period: String,
    #[serde(default)]
    pub sign_on_bonus_cents: Option<i64>,
    pub start_date: String,
    #[serde(default)]
    pub variable_pay_target_cents: Option<i64>,
}

#[derive(Serialize)]
struct Snapshot<'a> {
    letter: &'a str,
    terms: &'a Terms,
    v: u8,
}

/// The canonical offer snapshot (RFC 8785). Its strings and integers serialize in the shortest
/// escaping, and its keys are in order by construction.
pub fn canonical_snapshot(letter: &str, terms: &Terms) -> Vec<u8> {
    serde_json::to_vec(&Snapshot {
        letter,
        terms,
        v: 1,
    })
    .expect("strings and integers always serialize")
}

/// The digest approvers approve and the candidate signs.
pub fn snapshot_sha256(letter: &str, terms: &Terms) -> [u8; 32] {
    Sha256::digest(canonical_snapshot(letter, terms)).into()
}

#[cfg(test)]
#[path = "letter_tests.rs"]
mod tests;
