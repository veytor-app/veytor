//! The `eu` pack: the 27 member states of the European Union (spec §8).
//!
//! The organization tax ID is the VAT number: the member state's prefix (`EL` for Greece) and
//! its national format, for all 27 (`member_states.tsv`, [`national_formats`]). The input may
//! carry the prefix or not (a value that already fits a national format, such as the French
//! `FR020204095` with key `FR`, is kept whole); the normalized and formatted values always carry
//! it. Check digits are verified for `DE`, `FR`, `IT`, `ES`, and `NL` ([`checksums`]); the other
//! states are format-only until a later ticket adds them.
//!
//! The euro-area list in `member_states.tsv` is not a second source of defaults: currencies come
//! from `countries.tsv`, and a test keeps the two in agreement.

mod checksums;
#[cfg(test)]
mod tests;

mod privacy;

use super::{Disclosure, disclosure_version};
use crate::imports::model::DateFormat;
use std::sync::LazyLock;

use super::business_calendar::NO_HOLIDAYS;
use super::job_rules::{
    self, JobRuleFiles, PackJobRules, PayTransparencyRule, RangeRequired, RuleFile,
};
use super::messaging::{MessageFiles, MessageKind};
use super::privacy::NoticeLocale;
use super::privacy::PrivacyProfile;
use super::{
    BusinessCalendar, ContractType, CountryCode, CountryPack, EmploymentType, PackId, PhonePlan,
    TaxId, TaxIdError, TaxIdKind, TaxIdSubject,
};
use crate::jobs::JobLanguage;
use crate::messaging::ChannelKind;

impl TaxIdKind {
    /// A European Union VAT identification number.
    pub const VAT: TaxIdKind = TaxIdKind::new("vat", "VAT number", TaxIdSubject::Organization);
}

static KINDS: [TaxIdKind; 1] = [TaxIdKind::VAT];

const MEMBER_STATES: &str = include_str!("member_states.tsv");

/// One row of `member_states.tsv`.
struct MemberState {
    country: CountryCode,
    vat_prefix: &'static str,
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the defaults test"))]
    euro: bool,
}

static STATES: LazyLock<Vec<MemberState>> = LazyLock::new(|| {
    MEMBER_STATES
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let columns: Vec<&'static str> = line.split('\t').collect();
            let [code, vat_prefix, area] = columns[..] else {
                panic!("member_states.tsv: malformed line {line:?}");
            };
            MemberState {
                country: CountryCode::parse(code)
                    .unwrap_or_else(|| panic!("member_states.tsv: unknown code {code:?}")),
                vat_prefix,
                euro: match area {
                    "euro" => true,
                    "national" => false,
                    _ => panic!("member_states.tsv: unknown currency area in {line:?}"),
                },
            }
        })
        .collect()
});

static COUNTRIES: LazyLock<Vec<CountryCode>> =
    LazyLock::new(|| STATES.iter().map(|state| state.country).collect());

fn state(country: CountryCode) -> Option<&'static MemberState> {
    STATES.iter().find(|state| state.country == country)
}

/// The contract types of a job in a member state (job requisitions spec §6.1). A new type is one more line.
static CONTRACT_TYPES: [ContractType; 6] = [
    ContractType {
        id: "permanent",
        label: "Permanent contract",
        employment_type: EmploymentType::FullTime,
    },
    ContractType {
        id: "fixed_term",
        label: "Fixed-term contract",
        employment_type: EmploymentType::Temporary,
    },
    ContractType {
        id: "part_time",
        label: "Part-time contract",
        employment_type: EmploymentType::PartTime,
    },
    ContractType {
        id: "temporary_agency",
        label: "Temporary agency work",
        employment_type: EmploymentType::Temporary,
    },
    ContractType {
        id: "freelance",
        label: "Freelance",
        employment_type: EmploymentType::Contractor,
    },
    ContractType {
        id: "internship",
        label: "Internship or traineeship",
        employment_type: EmploymentType::Intern,
    },
];

/// The committed ISO 3166-2 subdivision list (job requisitions spec §5.5).
const SUBDIVISIONS_FILE: &str = include_str!("subdivisions.tsv");

static SUBDIVISIONS: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| super::subdivision_list("eu/subdivisions.tsv", SUBDIVISIONS_FILE, &COUNTRIES));

/// The legal guardrail's files of the pack (job requisitions spec §6.3, ADR 0005 §4).
static JOB_RULE_FILES: JobRuleFiles = JobRuleFiles {
    rules: RuleFile {
        name: "job_rules.tsv",
        text: include_str!("job_rules.tsv"),
    },
    phrases: &[
        (
            JobLanguage::EnUs,
            RuleFile {
                name: "job_phrases.en-US.tsv",
                text: include_str!("job_phrases.en-US.tsv"),
            },
        ),
        (
            JobLanguage::PtBr,
            RuleFile {
                name: "job_phrases.pt-BR.tsv",
                text: include_str!("job_phrases.pt-BR.tsv"),
            },
        ),
    ],
    vectors: &[
        (
            JobLanguage::EnUs,
            RuleFile {
                name: "job_vectors.en-US.tsv",
                text: include_str!("job_vectors.en-US.tsv"),
            },
        ),
        (
            JobLanguage::PtBr,
            RuleFile {
                name: "job_vectors.pt-BR.tsv",
                text: include_str!("job_vectors.pt-BR.tsv"),
            },
        ),
    ],
    data: &[],
};

static JOB_RULES: LazyLock<PackJobRules> = LazyLock::new(|| {
    job_rules::parse(
        PackId("eu"),
        &JOB_RULE_FILES,
        Some(super::generic::baseline_job_rules()),
    )
});

/// The pack's national phone plans (ADR 0010 section 2).
static CALENDARS: LazyLock<std::collections::BTreeMap<CountryCode, BusinessCalendar>> =
    LazyLock::new(|| {
        super::business_calendar::parse(
            "eu/outreach/holidays.tsv",
            include_str!("outreach/holidays.tsv"),
            &COUNTRIES,
        )
    });

static PHONE_PLANS: LazyLock<std::collections::BTreeMap<CountryCode, super::phone::PhonePlan>> =
    LazyLock::new(|| super::phone::parse("eu/phone.tsv", include_str!("phone.tsv"), &COUNTRIES));

pub(super) struct EuPack;

/// The messages of the pack's screening conversations (async screening spec §6.3).
static MESSAGES: MessageFiles = MessageFiles {
    texts: &[
        (
            MessageKind::Opening,
            NoticeLocale::EnUs,
            include_str!("messaging/opening.en-US.txt"),
        ),
        (
            MessageKind::Opening,
            NoticeLocale::PtBr,
            include_str!("messaging/opening.pt-BR.txt"),
        ),
        (
            MessageKind::OpeningSms,
            NoticeLocale::EnUs,
            include_str!("messaging/opening_sms.en-US.txt"),
        ),
        (
            MessageKind::OpeningSms,
            NoticeLocale::PtBr,
            include_str!("messaging/opening_sms.pt-BR.txt"),
        ),
        (
            MessageKind::Prompt,
            NoticeLocale::EnUs,
            include_str!("messaging/prompt.en-US.txt"),
        ),
        (
            MessageKind::Prompt,
            NoticeLocale::PtBr,
            include_str!("messaging/prompt.pt-BR.txt"),
        ),
        (
            MessageKind::ConsentAck,
            NoticeLocale::EnUs,
            include_str!("messaging/consent_ack.en-US.txt"),
        ),
        (
            MessageKind::ConsentAck,
            NoticeLocale::PtBr,
            include_str!("messaging/consent_ack.pt-BR.txt"),
        ),
        (
            MessageKind::ConsentAckUnverifiedNumber,
            NoticeLocale::EnUs,
            include_str!("messaging/consent_ack_unverified_number.en-US.txt"),
        ),
        (
            MessageKind::ConsentAckUnverifiedNumber,
            NoticeLocale::PtBr,
            include_str!("messaging/consent_ack_unverified_number.pt-BR.txt"),
        ),
        (
            MessageKind::FollowUp,
            NoticeLocale::EnUs,
            include_str!("messaging/follow_up.en-US.txt"),
        ),
        (
            MessageKind::FollowUp,
            NoticeLocale::PtBr,
            include_str!("messaging/follow_up.pt-BR.txt"),
        ),
        (
            MessageKind::OptOutAck,
            NoticeLocale::EnUs,
            include_str!("messaging/opt_out_ack.en-US.txt"),
        ),
        (
            MessageKind::OptOutAck,
            NoticeLocale::PtBr,
            include_str!("messaging/opt_out_ack.pt-BR.txt"),
        ),
        (
            MessageKind::Closing,
            NoticeLocale::EnUs,
            include_str!("messaging/closing.en-US.txt"),
        ),
        (
            MessageKind::Closing,
            NoticeLocale::PtBr,
            include_str!("messaging/closing.pt-BR.txt"),
        ),
        (
            MessageKind::Resume,
            NoticeLocale::EnUs,
            include_str!("messaging/resume.en-US.txt"),
        ),
        (
            MessageKind::Resume,
            NoticeLocale::PtBr,
            include_str!("messaging/resume.pt-BR.txt"),
        ),
        (
            MessageKind::ContactAttestation,
            NoticeLocale::EnUs,
            include_str!("messaging/contact_attestation.en-US.txt"),
        ),
        (
            MessageKind::ContactAttestation,
            NoticeLocale::PtBr,
            include_str!("messaging/contact_attestation.pt-BR.txt"),
        ),
    ],
    stop_keywords: &[
        (
            NoticeLocale::EnUs,
            include_str!("messaging/stop_keywords.en-US.txt"),
        ),
        (
            NoticeLocale::PtBr,
            include_str!("messaging/stop_keywords.pt-BR.txt"),
        ),
    ],
};

impl CountryPack for EuPack {
    fn import_defaults(&self) -> (NoticeLocale, DateFormat) {
        (NoticeLocale::EnUs, DateFormat::DayMonthYear)
    }

    fn header_synonyms(&self) -> &'static str {
        include_str!("imports/header_synonyms.tsv")
    }

    fn job_rule_files(&self) -> &'static JobRuleFiles {
        &JOB_RULE_FILES
    }

    fn job_rules(&self) -> &'static PackJobRules {
        &JOB_RULES
    }

    fn screening_channels(&self, _country: CountryCode) -> &'static [ChannelKind] {
        static CHANNELS: [ChannelKind; 2] = [ChannelKind::Whatsapp, ChannelKind::Email];
        &CHANNELS
    }

    fn interview_mail(&self, locale: NoticeLocale, opt_out: bool) -> &'static str {
        match (locale, opt_out) {
            (NoticeLocale::EnUs, false) => include_str!("interviews/invitation.en-US.txt"),
            (NoticeLocale::PtBr, false) => include_str!("interviews/invitation.pt-BR.txt"),
            (NoticeLocale::EnUs, true) => include_str!("interviews/opt_out.en-US.txt"),
            (NoticeLocale::PtBr, true) => include_str!("interviews/opt_out.pt-BR.txt"),
        }
    }

    fn practice_question(&self, locale: NoticeLocale) -> &'static str {
        match locale {
            NoticeLocale::EnUs => include_str!("interviews/practice.en-US.txt"),
            NoticeLocale::PtBr => include_str!("interviews/practice.pt-BR.txt"),
        }
        .trim()
    }

    fn interview_disclosures(&self) -> &'static [Disclosure] {
        static TEXTS: [Disclosure; 2] = disclosure_version!(
            1,
            "interviews/ai_disclosure.en-US.md",
            "interviews/ai_disclosure.pt-BR.md"
        );
        &TEXTS
    }

    fn offer_disclosures(&self) -> &'static [Disclosure] {
        static TEXTS: [Disclosure; 2] = disclosure_version!(
            1,
            "offers/esign_disclosure.1.en-US.txt",
            "offers/esign_disclosure.1.pt-BR.txt"
        );
        &TEXTS
    }

    fn business_calendar(&self, country: CountryCode) -> &'static BusinessCalendar {
        CALENDARS.get(&country).unwrap_or(&NO_HOLIDAYS)
    }

    fn messaging_files(&self) -> &'static MessageFiles {
        &MESSAGES
    }

    fn pay_transparency(&self, country: CountryCode) -> PayTransparencyRule {
        if !COUNTRIES.contains(&country) {
            return PayTransparencyRule::NONE;
        }
        PayTransparencyRule {
            range_required: RangeRequired::Always,
            range_required_rule: Some("eu.pay.range_required"),
            ..PayTransparencyRule::NONE
        }
    }

    fn id(&self) -> PackId {
        PackId("eu")
    }

    fn countries(&self) -> &'static [CountryCode] {
        &COUNTRIES
    }

    fn phone_plan(&self, country: CountryCode) -> Option<PhonePlan> {
        PHONE_PLANS.get(&country).copied()
    }

    fn privacy_profile(&self, _country: CountryCode) -> PrivacyProfile {
        privacy::privacy_profile()
    }

    fn contract_types(&self, country: CountryCode) -> &'static [ContractType] {
        if state(country).is_some() {
            &CONTRACT_TYPES
        } else {
            &[]
        }
    }

    fn subdivisions(&self, country: CountryCode) -> &'static [&'static str] {
        super::subdivisions_in(&SUBDIVISIONS, country)
    }

    fn tax_id_kinds(&self, country: CountryCode) -> &'static [TaxIdKind] {
        if state(country).is_some() {
            &KINDS
        } else {
            &[]
        }
    }

    fn validate_tax_id(
        &self,
        country: CountryCode,
        kind: TaxIdKind,
        input: &str,
    ) -> Result<TaxId, TaxIdError> {
        let Some(state) = state(country).filter(|_| kind == TaxIdKind::VAT) else {
            return Err(TaxIdError::UnsupportedKind);
        };
        let normalized = super::normalize_tax_id(input);
        let formats = national_formats(country);
        let fits = |value: &str| {
            formats
                .iter()
                .any(|pattern| matches_pattern(pattern, value))
        };
        // A value that already fits a national format is kept whole, even when it starts with
        // the prefix letters: a French key can be `FR` itself (`FR020204095`). No prefixed value
        // fits a national format, so this never misreads a prefixed number.
        let national = if fits(&normalized) {
            normalized.as_str()
        } else {
            normalized
                .strip_prefix(state.vat_prefix)
                .filter(|rest| fits(rest))
                .ok_or(TaxIdError::InvalidFormat)?
        };
        checksums::verify(country.as_str(), national)?;
        let value = format!("{}{national}", state.vat_prefix);
        Ok(TaxId::new(kind, country, value.clone(), value))
    }
}

/// The national part of each state's VAT number, after the prefix, as patterns of the same
/// length as the value: `#` is a digit, `@` an uppercase letter, `*` a digit or an uppercase
/// letter, `?` an uppercase letter, `+`, or `*`; any other character stands for itself.
/// Source: European Commission, VIES, "VAT number validation", the format of each member state.
fn national_formats(country: CountryCode) -> &'static [&'static str] {
    match country.as_str() {
        "AT" => &["U########"],
        "BE" => &["##########"],
        "BG" => &["#########", "##########"],
        "CY" => &["########@"],
        "CZ" => &["########", "#########", "##########"],
        "DE" => &["#########"],
        "DK" => &["########"],
        "EE" => &["#########"],
        "ES" => &["*#######*"],
        "FI" => &["########"],
        "FR" => &["**#########"],
        "GR" => &["#########"],
        "HR" => &["###########"],
        "HU" => &["########"],
        "IE" => &["#######@", "#######@@", "#?#####@"],
        "IT" => &["###########"],
        "LT" => &["#########", "############"],
        "LU" => &["########"],
        "LV" => &["###########"],
        "MT" => &["########"],
        "NL" => &["#########B##"],
        "PL" => &["##########"],
        "PT" => &["#########"],
        "RO" => &[
            "##",
            "###",
            "####",
            "#####",
            "######",
            "#######",
            "########",
            "#########",
            "##########",
        ],
        "SE" => &["##########01"],
        "SI" => &["########"],
        "SK" => &["##########"],
        _ => &[],
    }
}

fn matches_pattern(pattern: &str, value: &str) -> bool {
    pattern.len() == value.len()
        && pattern.bytes().zip(value.bytes()).all(|(p, v)| match p {
            b'#' => v.is_ascii_digit(),
            b'@' => v.is_ascii_uppercase(),
            b'*' => v.is_ascii_digit() || v.is_ascii_uppercase(),
            b'?' => v.is_ascii_uppercase() || v == b'+' || v == b'*',
            literal => v == literal,
        })
}
