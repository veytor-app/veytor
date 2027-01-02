//! The Country Pack engine (spec §8).
//!
//! Country-specific rules live in one directory per pack (`us/`, `eu/`, `br/`, `generic/`), and
//! nowhere else (REL-06). This module holds what every pack shares:
//!
//! - [`CountryCode`] and the regional defaults of every officially assigned ISO 3166-1 alpha-2
//!   code, read from the committed `countries.tsv`. That table is the single source of the
//!   currency and distance defaults: the packs and `bootstrap` both read it.
//! - The [`CountryPack`] trait and the [`CountryPackRegistry`], which resolves every country to
//!   exactly one pack, the generic pack being the fallback.
//! - [`TaxId`], [`TaxIdKind`], and [`TaxIdError`], the result of validating a tax ID.
//! - [`privacy`]: consent purposes, notices, and the [`PrivacyProfile`] each pack states, with
//!   the rule that combines two of them.
//! - The job profile of each pack (job requisitions spec §6.1): its [`ContractType`]s and the
//!   ISO 3166-2 subdivisions a job may be located in, each pack's own data in its directory.
//! - [`Currency`]: the ISO 4217 codes and minor unit exponents of the committed `currencies.tsv`.
//!
//! Adding a pack is adding a directory and one line in [`PACKS`].

/// The words for sex or age that a talent search does not rank by, in every country.
pub(crate) const PROTECTED_SEARCH_TERMS: &str = include_str!("generic/protected_search_terms.tsv");

mod br;
mod business_calendar;
mod currencies;
mod disclosures;
mod eu;
mod generic;
pub mod job_rules;
pub mod messaging;
mod phone;
#[cfg(test)]
mod postal_tests;
pub mod privacy;
mod tax_id;
#[cfg(test)]
mod test_support;
mod us;

pub use business_calendar::BusinessCalendar;
pub use currencies::Currency;
pub(crate) use disclosures::disclosure_version;
pub use disclosures::{Disclosure, current_disclosure, disclosure};
pub use job_rules::{
    FieldKind, JobRule, JobRuleFiles, PackJobRules, PayTransparencyRule, RangeRequired,
    RuleCategory, RuleScope, Severity, VectorField,
};
pub use messaging::{MessageFiles, MessageKind};
pub use phone::PhonePlan;
pub use privacy::{
    Notice, NoticeKind, NoticeLocale, NoticeValues, Notices, PrivacyProfile, Purpose,
    RetentionRule, RightsDeadlines, notice_sha256,
};
pub use tax_id::{TaxId, TaxIdError, TaxIdKind, TaxIdSubject, normalize_tax_id};

use crate::imports::model::DateFormat;
use crate::messaging::ChannelKind;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::LazyLock;

/// The longest stored postal code.
pub const MAX_POSTAL_CODE_CHARS: usize = 16;

/// The committed table: code, currency, distance unit.
const COUNTRIES: &str = include_str!("countries.tsv");

/// The default time zone of each country.
const COUNTRY_TIMEZONES: &str = include_str!("country_timezones.tsv");

/// A distance unit shown to users of a business unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DistanceUnit {
    Km,
    Mi,
}

impl DistanceUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Km => "km",
            Self::Mi => "mi",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "km" => Some(Self::Km),
            "mi" => Some(Self::Mi),
            _ => None,
        }
    }
}

/// A country's defaults for a new business unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionalDefaults {
    /// ISO 4217 alphabetic code.
    pub currency_code: &'static str,
    pub distance_unit: DistanceUnit,
}

/// An officially assigned ISO 3166-1 alpha-2 code, uppercase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CountryCode(&'static str);

impl CountryCode {
    /// Accepts exactly an assigned code in uppercase, such as `BR`. Anything else is `None`.
    pub fn parse(value: &str) -> Option<Self> {
        TABLE
            .get_key_value(value)
            .map(|(code, _)| CountryCode(code))
    }

    pub fn as_str(self) -> &'static str {
        self.0
    }

    /// The country's row of `countries.tsv`. Callers outside the engine ask the country's pack
    /// ([`CountryPack::defaults`]).
    fn table_defaults(self) -> RegionalDefaults {
        TABLE[self.0]
    }

    /// Accepts an assigned alpha-2 or alpha-3 code in any case, as an imported file writes it
    /// (migration importer spec §6.3).
    pub fn parse_any_form(value: &str) -> Option<Self> {
        let upper = value.to_ascii_uppercase();
        match ALPHA3.get(upper.as_str()) {
            Some(alpha2) => Self::parse(alpha2),
            None => Self::parse(&upper),
        }
    }

    /// Every assigned code, in alphabetical order.
    pub fn all() -> impl Iterator<Item = CountryCode> {
        TABLE.keys().map(|code| CountryCode(code))
    }
}

impl fmt::Display for CountryCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// The ID of a country pack, such as `us` or `generic`. It is the pack's directory name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PackId(&'static str);

impl PackId {
    pub fn as_str(self) -> &'static str {
        self.0
    }
}

impl fmt::Display for PackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// A kind of engagement a pack knows, such as `clt` in Brazil or `contractor` in the US (job
/// requisitions spec §6.1). The `pt-BR` label lives in the frontend's locale bundle under the
/// pack and the ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContractType {
    /// Stable English `snake_case`, unique within its pack.
    pub id: &'static str,
    /// The `en-US` label.
    pub label: &'static str,
    /// What a public job posting calls it (career site spec §7.7).
    pub employment_type: EmploymentType,
}

/// A schema.org `employmentType` of a `JobPosting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmploymentType {
    FullTime,
    PartTime,
    Contractor,
    Temporary,
    Intern,
    Other,
}

impl EmploymentType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FullTime => "FULL_TIME",
            Self::PartTime => "PART_TIME",
            Self::Contractor => "CONTRACTOR",
            Self::Temporary => "TEMPORARY",
            Self::Intern => "INTERN",
            Self::Other => "OTHER",
        }
    }
}

/// The rules of one region: which countries it covers, their defaults, and their tax IDs.
pub trait CountryPack: Send + Sync {
    /// The pack's ID, such as `us`, `eu`, `br`, or `generic`.
    fn id(&self) -> PackId;

    /// The default assessment notice is shared by packs without a local refinement.
    fn assessment_notice(&self, locale: NoticeLocale) -> &'static str {
        match locale {
            NoticeLocale::EnUs => include_str!("generic/assessments/notice.en-US.txt"),
            NoticeLocale::PtBr => include_str!("generic/assessments/notice.pt-BR.txt"),
        }
    }

    fn assessment_timing(&self, locale: NoticeLocale, minutes: Option<u16>) -> String {
        generic::assessment_timing(locale, minutes)
    }

    fn assessment_invitation(&self, locale: NoticeLocale) -> &'static str {
        match locale {
            NoticeLocale::EnUs => include_str!("generic/assessments/invitation.en-US.txt"),
            NoticeLocale::PtBr => include_str!("generic/assessments/invitation.pt-BR.txt"),
        }
    }

    /// The countries this pack covers. Every assigned code is covered by exactly one pack.
    fn countries(&self) -> &'static [CountryCode];

    /// The stored form of a postal code of `country` (resume matching spec §6.5), or `None` for
    /// input that is not a postal code. This default fits any country: uppercase letters and
    /// digits, trimmed, with spaces collapsed.
    fn normalize_postal_code(&self, _country: CountryCode, input: &str) -> Option<String> {
        let code = input.split_whitespace().collect::<Vec<_>>().join(" ");
        let code = code.to_ascii_uppercase();
        let allowed = |c: char| c.is_ascii_alphanumeric() || c == ' ' || c == '-';
        (code.chars().any(|c| c.is_ascii_alphanumeric())
            && code.len() <= MAX_POSTAL_CODE_CHARS
            && code.chars().all(allowed))
        .then_some(code)
    }

    /// The default currency and distance unit of a new business unit in `country`.
    fn defaults(&self, country: CountryCode) -> RegionalDefaults {
        country.table_defaults()
    }

    /// The national phone plan of `country` (ADR 0010 section 2), or `None` for a country this
    /// pack has no calling code for: a candidate of that country is created with the number in
    /// international form.
    fn phone_plan(&self, _country: CountryCode) -> Option<PhonePlan> {
        None
    }

    /// The one form of an E.164 mobile number of the pack's countries, for a number that
    /// providers also write another way (ADR 0018 A6). `None` for every other number.
    fn canonical_mobile(&self, _e164: &str) -> Option<String> {
        None
    }

    /// The tax ID kinds used in `country`, the organization kind first. Empty for a country
    /// this pack does not cover.
    fn tax_id_kinds(&self, country: CountryCode) -> &'static [TaxIdKind];

    /// The person tax ID that an application form in `country` asks for, where one is customary
    /// (career-site-and-fast-apply §7.6). It is always optional for the applicant.
    fn application_tax_id(&self, _country: CountryCode) -> Option<TaxIdKind> {
        None
    }

    /// Validates and normalizes a tax ID of `kind` in `country`. A kind that `country` does not
    /// use, or a country this pack does not cover, is [`TaxIdError::UnsupportedKind`].
    fn validate_tax_id(
        &self,
        country: CountryCode,
        kind: TaxIdKind,
        input: &str,
    ) -> Result<TaxId, TaxIdError>;

    /// The privacy profile of `country` (consent and privacy spec §6.2): consent notices,
    /// rights deadlines, retention, legal hold, and talent pool validity. The values live in the
    /// pack's directory (REL-06). The packs of this release use one profile for all their
    /// countries.
    fn privacy_profile(&self, country: CountryCode) -> PrivacyProfile;

    /// The contract types a job in `country` may have (job requisitions spec §6.1). Empty for a
    /// country this pack does not cover.
    fn contract_types(&self, country: CountryCode) -> &'static [ContractType];

    /// The ISO 3166-2 subdivision codes a job in `country` may name, from the pack's committed
    /// list, in alphabetical order (job requisitions spec §5.5). Empty for a country without a
    /// list, and for one this pack does not cover.
    fn subdivisions(&self, _country: CountryCode) -> &'static [&'static str] {
        &[]
    }

    /// The legal guardrail's committed files of the pack (job requisitions spec §6.3, ADR 0005
    /// §4).
    fn job_rule_files(&self) -> &'static JobRuleFiles;

    /// The pack's lists of instructions aimed at an AI system, one for each language it owns
    /// (resume parsing spec §6.3). English has its list in `resumes`.
    fn injection_phrases(&self) -> &'static [crate::resumes::authenticity::PhraseList] {
        &[]
    }

    /// The pack's own guardrail rules and phrases, parsed once. The generic pack's are the
    /// baseline every job is also checked against ([`CountryPackRegistry::baseline_job_rules`]).
    fn job_rules(&self) -> &'static PackJobRules;

    /// The pay transparency rule of a job in `country` (job requisitions spec §6.2). A rule that
    /// asks for nothing for a country this pack does not cover.
    fn pay_transparency(&self, country: CountryCode) -> PayTransparencyRule;

    /// The channels a screening of a job in `country` may use, in the order routing tries them
    /// (async screening spec §7.2, decision P4): the employer's market decides.
    fn screening_channels(&self, country: CountryCode) -> &'static [ChannelKind];

    /// Every e-signature disclosure the pack ever published (offers spec §6.4), from its
    /// `offers` directory.
    fn interview_mail(&self, locale: NoticeLocale, opt_out: bool) -> &'static str;
    fn interview_disclosures(&self) -> &'static [Disclosure];
    fn practice_question(&self, locale: NoticeLocale) -> &'static str;

    fn offer_disclosures(&self) -> &'static [Disclosure];

    /// The business days of `country` (outbound sourcing spec §6.3), from the pack's
    /// `outreach/holidays.tsv`: weekends only for a country without holidays there, and for one
    /// this pack does not cover.
    fn business_calendar(&self, country: CountryCode) -> &'static BusinessCalendar;

    /// The pack's screening messages and stop keywords (async screening spec §6.3).
    fn messaging_files(&self) -> &'static MessageFiles;

    /// The column headers the pack's importer recognizes (migration importer spec §6.2): one
    /// `target<TAB>header` per line. The generic pack's apply to every country.
    fn header_synonyms(&self) -> &'static str;

    /// The locale and date format an import takes when its mapping names none (migration
    /// importer spec §6.2).
    fn import_defaults(&self) -> (NoticeLocale, DateFormat) {
        (NoticeLocale::EnUs, DateFormat::YearMonthDay)
    }

    /// The kind of tax ID an organization (a business unit) has in `country`, if any.
    fn organization_tax_id_kind(&self, country: CountryCode) -> Option<TaxIdKind> {
        self.tax_id_kinds(country)
            .iter()
            .copied()
            .find(|kind| kind.subject() == TaxIdSubject::Organization)
    }
}

/// The fixed interview follow-ups, one per line in STAR order: situation, task, action, result.
pub fn follow_up_questions(locale: NoticeLocale) -> &'static str {
    match locale {
        NoticeLocale::EnUs => include_str!("generic/interviews/follow_up.en-US.txt"),
        NoticeLocale::PtBr => include_str!("generic/interviews/follow_up.pt-BR.txt"),
    }
}

/// Every pack. The generic pack is last: it covers every country no other pack covers.
static PACKS: [&dyn CountryPack; 4] =
    [&us::UsPack, &eu::EuPack, &br::BrPack, &generic::GenericPack];

/// Resolves a country to its pack.
pub struct CountryPackRegistry;

impl CountryPackRegistry {
    /// Every pack, the generic pack last.
    pub fn packs() -> &'static [&'static dyn CountryPack] {
        &PACKS
    }

    /// The pack that covers `country`, or the generic pack.
    pub fn for_country(country: CountryCode) -> &'static dyn CountryPack {
        dedicated_packs()
            .iter()
            .copied()
            .find(|pack| pack.countries().contains(&country))
            .unwrap_or(&generic::GenericPack)
    }

    /// The stored form of a postal code of `country`, from its pack.
    pub fn normalize_postal_code(country: CountryCode, input: &str) -> Option<String> {
        Self::for_country(country).normalize_postal_code(country, input)
    }

    /// The default IANA time zone of `country`, for a recipient who has none of their own.
    pub fn default_time_zone(country: CountryCode) -> &'static str {
        TIMEZONES
            .get(country.as_str())
            .copied()
            .expect("country_timezones.tsv names every country of countries.tsv")
    }

    /// The business days of `country`, from its pack.
    pub fn business_calendar(country: CountryCode) -> &'static BusinessCalendar {
        Self::for_country(country).business_calendar(country)
    }

    /// The phone plan of `country`, from its pack.
    pub fn phone_plan(country: CountryCode) -> Option<PhonePlan> {
        Self::for_country(country).phone_plan(country)
    }

    /// The privacy profile of `country`, from its pack.
    pub fn privacy_profile(country: CountryCode) -> PrivacyProfile {
        Self::for_country(country).privacy_profile(country)
    }

    /// The country's English name, as a public job posting writes it.
    pub fn english_country_name(country: CountryCode) -> &'static str {
        ENGLISH_NAMES
            .get(country.as_str())
            .copied()
            .expect("country_names.en-US.tsv names every country of countries.tsv")
    }

    /// The contract types of the country's pack.
    pub fn contract_types(country: CountryCode) -> &'static [ContractType] {
        Self::for_country(country).contract_types(country)
    }

    /// The ISO 3166-2 subdivisions of `country`, from its pack.
    pub fn subdivisions(country: CountryCode) -> &'static [&'static str] {
        Self::for_country(country).subdivisions(country)
    }

    /// The country whose committed subdivision list holds `code`, such as `US` for `US-CO`, or
    /// `None` when no list holds it.
    pub fn subdivision_country(code: &str) -> Option<CountryCode> {
        let country = CountryCode::parse(code.get(..2)?)?;
        Self::subdivisions(country)
            .binary_search(&code)
            .is_ok()
            .then_some(country)
    }

    /// The baseline guardrail rules every job is checked against: the generic pack's.
    pub fn baseline_job_rules() -> &'static PackJobRules {
        generic::baseline_job_rules()
    }

    /// The pay transparency rule of `country`, from its pack.
    pub fn pay_transparency(country: CountryCode) -> PayTransparencyRule {
        Self::for_country(country).pay_transparency(country)
    }

    /// The version of the guardrail rule set of this build (ADR 0005 §4): `jr1-` and 16
    /// hexadecimal characters of a hash over the matcher's version and every pack's rule,
    /// phrase, and data files. Computed once per process.
    pub fn rules_version() -> &'static str {
        static VERSION: LazyLock<String> =
            LazyLock::new(|| job_rules::rules_version(CountryPackRegistry::packs()));
        &VERSION
    }

    /// Validates a tax ID with the pack of `country`.
    pub fn validate_tax_id(
        country: CountryCode,
        kind: TaxIdKind,
        input: &str,
    ) -> Result<TaxId, TaxIdError> {
        Self::for_country(country).validate_tax_id(country, kind, input)
    }
}

/// The decimal places of the minor unit of an ISO 4217 currency.
pub fn currency_exponent(code: &str) -> u32 {
    match code {
        "BIF" | "CLP" | "DJF" | "GNF" | "ISK" | "JPY" | "KMF" | "KRW" | "PYG" | "RWF" | "UGX"
        | "UYI" | "VND" | "VUV" | "XAF" | "XOF" | "XPF" => 0,
        "BHD" | "IQD" | "JOD" | "KWD" | "LYD" | "OMR" | "TND" => 3,
        _ => 2,
    }
}

/// Whether `code` is the ISO 4217 currency of at least one country in the committed table. A
/// business unit may use any of them, whatever its country (spec §5.2).
pub fn is_known_currency(code: &str) -> bool {
    TABLE
        .values()
        .any(|defaults| defaults.currency_code == code)
}

/// Parses a pack's committed subdivision list (`subdivisions.tsv`, one ISO 3166-2 code per
/// line): every code is `XX-` followed by 1 to 3 uppercase letters or digits, the list is sorted
/// and has no duplicate, and `XX` is a country of `countries`.
fn subdivision_list(
    file: &'static str,
    text: &'static str,
    countries: &[CountryCode],
) -> Vec<&'static str> {
    let codes: Vec<&'static str> = text
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    for code in &codes {
        let (country, rest) = code
            .split_once('-')
            .unwrap_or_else(|| panic!("{file}: malformed code {code:?}"));
        assert!(
            (1..=3).contains(&rest.len())
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()),
            "{file}: malformed code {code:?}"
        );
        assert!(
            CountryCode::parse(country).is_some_and(|country| countries.contains(&country)),
            "{file}: {code:?} is not in a country of the pack"
        );
    }
    assert!(
        codes.windows(2).all(|pair| pair[0] < pair[1]),
        "{file}: not sorted, or a code is listed twice"
    );
    codes
}

/// The codes of `list` (sorted, as [`subdivision_list`] returns it) that belong to `country`.
fn subdivisions_in(list: &'static [&'static str], country: CountryCode) -> &'static [&'static str] {
    let start = list.partition_point(|code| code[..2] < *country.as_str());
    let end = list.partition_point(|code| code[..2] <= *country.as_str());
    &list[start..end]
}

/// Every pack except the generic one.
fn dedicated_packs() -> &'static [&'static dyn CountryPack] {
    &PACKS[..PACKS.len() - 1]
}

/// Alpha-3 to alpha-2.
static ALPHA3: LazyLock<BTreeMap<&'static str, &'static str>> = LazyLock::new(|| {
    include_str!("countries_alpha3.tsv")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.split_once('\t')
                .unwrap_or_else(|| panic!("countries_alpha3.tsv: malformed line {line:?}"))
        })
        .collect()
});

/// Alpha-2 to the default time zone.
static TIMEZONES: LazyLock<BTreeMap<&'static str, &'static str>> = LazyLock::new(|| {
    COUNTRY_TIMEZONES
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.split_once('\t')
                .unwrap_or_else(|| panic!("country_timezones.tsv: malformed line {line:?}"))
        })
        .collect()
});

/// Alpha-2 to the English name.
static ENGLISH_NAMES: LazyLock<BTreeMap<&'static str, &'static str>> = LazyLock::new(|| {
    include_str!("country_names.en-US.tsv")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.split_once('\t')
                .unwrap_or_else(|| panic!("country_names.en-US.tsv: malformed line {line:?}"))
        })
        .collect()
});

static TABLE: LazyLock<BTreeMap<&'static str, RegionalDefaults>> = LazyLock::new(|| {
    COUNTRIES
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut columns = line.split('\t');
            let (Some(code), Some(currency_code), Some(unit), None) = (
                columns.next(),
                columns.next(),
                columns.next(),
                columns.next(),
            ) else {
                panic!("countries.tsv: malformed line {line:?}");
            };
            let distance_unit = DistanceUnit::parse(unit)
                .unwrap_or_else(|| panic!("countries.tsv: unknown distance unit in {line:?}"));
            (
                code,
                RegionalDefaults {
                    currency_code,
                    distance_unit,
                },
            )
        })
        .collect()
});

/// Shared general STAR prompts for packs without a local override.
pub fn star_questions(locale: &str) -> &'static str {
    match locale {
        "pt-BR" => include_str!("generic/interviews/star.pt-BR.txt"),
        _ => include_str!("generic/interviews/star.en-US.txt"),
    }
}

pub fn criterion_question(locale: &str, criterion: &str) -> String {
    let template = match locale {
        "pt-BR" => include_str!("generic/interviews/criterion.pt-BR.txt"),
        _ => include_str!("generic/interviews/criterion.en-US.txt"),
    };
    messaging::fill(template.trim(), &[("criterion", criterion)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_interview_email_has_a_subject_and_only_known_placeholders() {
        for pack in CountryPackRegistry::packs() {
            for locale in [NoticeLocale::EnUs, NoticeLocale::PtBr] {
                for opt_out in [false, true] {
                    let template = pack.interview_mail(locale, opt_out);
                    let (subject, body) = template.split_once("\n---\n").expect(template);
                    assert!(!subject.trim().is_empty() && !body.trim().is_empty());
                    assert!(body.contains("{link}"), "{template}");
                    for part in template.split('{').skip(1) {
                        let name = part.split('}').next().unwrap_or_default();
                        assert!(
                            ["organization", "job", "expiry", "link"].contains(&name),
                            "{name}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn known_currencies_are_the_table_currencies() {
        for code in ["USD", "EUR", "BRL", "PLN", "GBP", "JPY"] {
            assert!(is_known_currency(code), "{code}");
        }
        for code in ["", "usd", "XXX", "US", "EURO"] {
            assert!(!is_known_currency(code), "{code}");
        }
    }

    #[test]
    fn the_table_has_every_assigned_code_once_and_well_formed() {
        let rows: Vec<&str> = COUNTRIES
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .collect();
        assert_eq!(rows.len(), 249, "ISO 3166-1 assigns 249 alpha-2 codes");
        assert_eq!(TABLE.len(), rows.len(), "a code is listed twice");
        for code in CountryCode::all() {
            let code = code.as_str();
            assert!(
                code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase()),
                "{code}"
            );
            let currency = TABLE[code].currency_code;
            assert!(
                currency.len() == 3 && currency.bytes().all(|b| b.is_ascii_uppercase()),
                "{code}: {currency}"
            );
        }
    }

    #[test]
    fn defaults_match_the_spec_examples() {
        let defaults = |code| CountryCode::parse(code).expect(code).table_defaults();
        assert_eq!(defaults("US").currency_code, "USD");
        assert_eq!(defaults("US").distance_unit, DistanceUnit::Mi);
        assert_eq!(defaults("BR").currency_code, "BRL");
        assert_eq!(defaults("BR").distance_unit, DistanceUnit::Km);
        assert_eq!(defaults("BG").currency_code, "EUR");
        assert_eq!(defaults("PL").currency_code, "PLN");
        assert_eq!(defaults("GB").distance_unit, DistanceUnit::Mi);
        assert_eq!(defaults("LR").distance_unit, DistanceUnit::Mi);
        assert_eq!(defaults("MM").distance_unit, DistanceUnit::Mi);
        assert_eq!(defaults("DE").distance_unit, DistanceUnit::Km);
    }

    #[test]
    fn only_exact_assigned_codes_parse() {
        for invalid in ["br", "Br", "XX", "BRA", "", " BR", "ZZ", "UK"] {
            assert!(CountryCode::parse(invalid).is_none(), "{invalid:?}");
        }
    }

    /// AC 6: every assigned code resolves to exactly one pack, and the registry finds it.
    #[test]
    fn every_assigned_code_resolves_to_exactly_one_pack() {
        for code in CountryCode::all() {
            let covering: Vec<PackId> = CountryPackRegistry::packs()
                .iter()
                .filter(|pack| pack.countries().contains(&code))
                .map(|pack| pack.id())
                .collect();
            assert_eq!(covering.len(), 1, "{code}: {covering:?}");
            assert_eq!(
                CountryPackRegistry::for_country(code).id(),
                covering[0],
                "{code}"
            );
        }
        let total: usize = CountryPackRegistry::packs()
            .iter()
            .map(|pack| pack.countries().len())
            .sum();
        assert_eq!(total, 249);
    }

    #[test]
    fn packs_list_only_assigned_codes_and_their_directories() {
        let ids: Vec<&str> = CountryPackRegistry::packs()
            .iter()
            .map(|pack| pack.id().as_str())
            .collect();
        assert_eq!(ids, ["us", "eu", "br", "generic"]);
        for pack in CountryPackRegistry::packs() {
            for code in pack.countries() {
                assert_eq!(
                    CountryCode::parse(code.as_str()),
                    Some(*code),
                    "{}",
                    pack.id()
                );
            }
        }
        let pack =
            |code: &str| CountryPackRegistry::for_country(CountryCode::parse(code).unwrap()).id();
        assert_eq!(pack("US").as_str(), "us");
        assert_eq!(pack("BR").as_str(), "br");
        assert_eq!(pack("DE").as_str(), "eu");
        assert_eq!(pack("GR").as_str(), "eu");
        assert_eq!(pack("GB").as_str(), "generic");
        assert_eq!(pack("JP").as_str(), "generic");
    }

    /// AC 6: the defaults of §8, read through each country's pack.
    #[test]
    fn pack_defaults_match_the_spec() {
        let defaults = |code: &str| {
            let country = CountryCode::parse(code).unwrap();
            CountryPackRegistry::for_country(country).defaults(country)
        };
        assert_eq!(defaults("US").currency_code, "USD");
        assert_eq!(defaults("BR").currency_code, "BRL");
        assert_eq!(defaults("BG").currency_code, "EUR");
        assert_eq!(defaults("PL").currency_code, "PLN");
        assert_eq!(defaults("DE").currency_code, "EUR");
        assert_eq!(defaults("GB").currency_code, "GBP");
        assert_eq!(defaults("JP").currency_code, "JPY");
        assert_eq!(defaults("CH").currency_code, "CHF");
        for code in CountryCode::all() {
            let expected = if ["US", "GB", "LR", "MM"].contains(&code.as_str()) {
                DistanceUnit::Mi
            } else {
                DistanceUnit::Km
            };
            assert_eq!(defaults(code.as_str()).distance_unit, expected, "{code}");
        }
    }

    #[test]
    fn organization_tax_id_kinds_per_pack() {
        let kind = |code: &str| {
            let country = CountryCode::parse(code).unwrap();
            CountryPackRegistry::for_country(country)
                .organization_tax_id_kind(country)
                .map(|kind| (kind.as_str(), kind.label()))
        };
        assert_eq!(kind("US"), Some(("ein", "EIN")));
        assert_eq!(kind("FR"), Some(("vat", "VAT number")));
        assert_eq!(kind("BR"), Some(("cnpj", "CNPJ")));
        assert_eq!(kind("JP"), Some(("tax_id", "Tax ID")));
        for code in CountryCode::all() {
            let pack = CountryPackRegistry::for_country(code);
            let kinds = pack.tax_id_kinds(code);
            assert!(!kinds.is_empty(), "{code}");
            assert_eq!(kinds[0].subject(), TaxIdSubject::Organization, "{code}");
        }
    }

    #[test]
    fn tax_id_kind_ids_are_unique() {
        let mut seen: BTreeMap<&str, &str> = BTreeMap::new();
        for code in CountryCode::all() {
            for kind in CountryPackRegistry::for_country(code).tax_id_kinds(code) {
                let previous = seen.insert(kind.as_str(), kind.label());
                assert!(
                    previous.is_none_or(|label| label == kind.label()),
                    "{}",
                    kind.as_str()
                );
            }
        }
        assert_eq!(
            seen.keys().copied().collect::<Vec<_>>(),
            ["cnpj", "cpf", "ein", "ssn", "tax_id", "vat"]
        );
    }

    /// Job requisitions spec §6.1: each pack's contract types, as the spec's table lists them.
    #[test]
    fn contract_types_per_pack_match_the_spec() {
        let ids = |code: &str| -> Vec<&str> {
            CountryPackRegistry::contract_types(CountryCode::parse(code).unwrap())
                .iter()
                .map(|kind| kind.id)
                .collect()
        };
        assert_eq!(
            ids("US"),
            [
                "full_time",
                "part_time",
                "temporary",
                "contractor",
                "internship"
            ]
        );
        let eu = [
            "permanent",
            "fixed_term",
            "part_time",
            "temporary_agency",
            "freelance",
            "internship",
        ];
        assert_eq!(ids("DE"), eu);
        assert_eq!(ids("PT"), eu);
        assert_eq!(
            ids("BR"),
            ["clt", "pj", "temporary", "internship", "apprentice"]
        );
        assert_eq!(
            ids("JP"),
            [
                "full_time",
                "part_time",
                "temporary",
                "contractor",
                "internship"
            ]
        );
        let label = |code: &str, id: &str| {
            CountryPackRegistry::contract_types(CountryCode::parse(code).unwrap())
                .iter()
                .find(|kind| kind.id == id)
                .map(|kind| kind.label)
        };
        assert_eq!(
            label("US", "contractor"),
            Some("Independent contractor (1099)")
        );
        assert_eq!(label("BR", "clt"), Some("CLT employment"));
        assert_eq!(
            label("FR", "temporary_agency"),
            Some("Temporary agency work")
        );
        assert_eq!(label("GB", "contractor"), Some("Contractor"));
    }

    /// Every country has contract types; each ID is `snake_case` and unique within its pack,
    /// each label non-empty; and a pack names none for a country it does not cover.
    #[test]
    fn contract_types_are_well_formed() {
        for code in CountryCode::all() {
            let kinds = CountryPackRegistry::contract_types(code);
            assert!(!kinds.is_empty(), "{code}");
            let mut seen = std::collections::BTreeSet::new();
            for kind in kinds {
                assert!(seen.insert(kind.id), "{code}: {} twice", kind.id);
                assert!(
                    kind.id.starts_with(|c: char| c.is_ascii_lowercase())
                        && kind
                            .id
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                    "{}",
                    kind.id
                );
                assert!(!kind.label.trim().is_empty(), "{}", kind.id);
            }
            for pack in CountryPackRegistry::packs() {
                if !pack.countries().contains(&code) {
                    assert!(pack.contract_types(code).is_empty(), "{} {code}", pack.id());
                    assert!(pack.subdivisions(code).is_empty(), "{} {code}", pack.id());
                }
            }
        }
    }

    /// Job requisitions spec §5.5: the US, Brazil, and every EU member state have committed
    /// subdivisions; other countries have none; each code is found back for its country only.
    #[test]
    fn subdivisions_are_listed_for_us_br_and_the_eu() {
        let subdivisions =
            |code: &str| CountryPackRegistry::subdivisions(CountryCode::parse(code).unwrap());
        assert_eq!(subdivisions("US").len(), 57);
        assert!(subdivisions("US").contains(&"US-CO"));
        assert!(subdivisions("US").contains(&"US-DC"));
        assert_eq!(subdivisions("BR").len(), 27);
        assert!(subdivisions("BR").contains(&"BR-SP"));
        assert!(subdivisions("DE").contains(&"DE-BY"));
        assert!(subdivisions("FR").contains(&"FR-75C"));
        assert!(subdivisions("GB").is_empty());
        assert!(subdivisions("JP").is_empty());
        for pack in CountryPackRegistry::packs() {
            if pack.id().as_str() == "generic" {
                continue;
            }
            for &country in pack.countries() {
                let list = pack.subdivisions(country);
                assert!(!list.is_empty(), "{country}");
                for code in list {
                    assert!(code.starts_with(&format!("{country}-")), "{code}");
                    assert_eq!(
                        CountryPackRegistry::subdivision_country(code),
                        Some(country)
                    );
                }
            }
        }
        for unknown in [
            "US-ZZ", "us-co", "US", "", "XX-01", "GB-ENG", "BR-SPX", "US-CO ",
        ] {
            assert_eq!(
                CountryPackRegistry::subdivision_country(unknown),
                None,
                "{unknown:?}"
            );
        }
    }

    #[test]
    fn the_registry_validates_with_the_country_pack() {
        let br = CountryCode::parse("BR").unwrap();
        let cnpj = CountryPackRegistry::validate_tax_id(br, TaxIdKind::CNPJ, "12.ABC.345/01DE-35");
        assert_eq!(cnpj.unwrap().formatted(), "12.ABC.345/01DE-35");
        assert_eq!(
            CountryPackRegistry::validate_tax_id(br, TaxIdKind::VAT, "DE136695976").unwrap_err(),
            TaxIdError::UnsupportedKind
        );
    }
}
