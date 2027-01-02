//! The `us` pack: the United States (spec §8).
//!
//! - EIN (organization): 9 digits, `XX-XXXXXXX`. The 2-digit prefix must be one the IRS assigns
//!   (`ein_prefixes.txt`). EIN has no check digit.
//! - SSN (person): 9 digits, `XXX-XX-XXXX`. The area is not `000`, `666`, or `900`–`999`, the
//!   group is not `00`, and the serial is not `0000`. SSN has no check digit.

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

#[cfg(test)]
mod tests;

impl TaxIdKind {
    /// United States Employer Identification Number.
    pub const EIN: TaxIdKind = TaxIdKind::new("ein", "EIN", TaxIdSubject::Organization);
    /// United States Social Security Number.
    pub const SSN: TaxIdKind = TaxIdKind::new("ssn", "SSN", TaxIdSubject::Person);
}

static COUNTRIES: [CountryCode; 1] = [CountryCode("US")];
static KINDS: [TaxIdKind; 2] = [TaxIdKind::EIN, TaxIdKind::SSN];

/// The committed list of assigned EIN prefixes.
const EIN_PREFIXES: &str = include_str!("ein_prefixes.txt");

static ASSIGNED_EIN_PREFIXES: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    EIN_PREFIXES
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .inspect(|prefix| {
            assert!(
                prefix.len() == 2 && prefix.bytes().all(|b| b.is_ascii_digit()),
                "ein_prefixes.txt: malformed line {prefix:?}"
            );
        })
        .collect()
});

/// The contract types of a US job (job requisitions spec §6.1). A new type is one more line.
static CONTRACT_TYPES: [ContractType; 5] = [
    ContractType {
        id: "full_time",
        label: "Full-time employee",
        employment_type: EmploymentType::FullTime,
    },
    ContractType {
        id: "part_time",
        label: "Part-time employee",
        employment_type: EmploymentType::PartTime,
    },
    ContractType {
        id: "temporary",
        label: "Temporary employee",
        employment_type: EmploymentType::Temporary,
    },
    ContractType {
        id: "contractor",
        label: "Independent contractor (1099)",
        employment_type: EmploymentType::Contractor,
    },
    ContractType {
        id: "internship",
        label: "Internship",
        employment_type: EmploymentType::Intern,
    },
];

/// The committed ISO 3166-2 subdivision list (job requisitions spec §5.5).
const SUBDIVISIONS_FILE: &str = include_str!("subdivisions.tsv");

static SUBDIVISIONS: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| super::subdivision_list("us/subdivisions.tsv", SUBDIVISIONS_FILE, &COUNTRIES));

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
    data: &[RuleFile {
        name: "pay_transparency.tsv",
        text: include_str!("pay_transparency.tsv"),
    }],
};

static JOB_RULES: LazyLock<PackJobRules> = LazyLock::new(|| {
    job_rules::parse(
        PackId("us"),
        &JOB_RULE_FILES,
        Some(super::generic::baseline_job_rules()),
    )
});

/// The states with a pay transparency law (job requisitions spec §6.2), sorted by code.
static PAY_TRANSPARENCY_SUBDIVISIONS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    job_rules::pay_transparency_subdivisions(JOB_RULE_FILES.data[0], &SUBDIVISIONS)
});

/// The pack's national phone plans (ADR 0010 section 2).
static CALENDARS: LazyLock<std::collections::BTreeMap<CountryCode, BusinessCalendar>> =
    LazyLock::new(|| {
        super::business_calendar::parse(
            "us/outreach/holidays.tsv",
            include_str!("outreach/holidays.tsv"),
            &COUNTRIES,
        )
    });

static PHONE_PLANS: LazyLock<std::collections::BTreeMap<CountryCode, super::phone::PhonePlan>> =
    LazyLock::new(|| super::phone::parse("us/phone.tsv", include_str!("phone.tsv"), &COUNTRIES));

pub(super) struct UsPack;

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

impl CountryPack for UsPack {
    fn import_defaults(&self) -> (NoticeLocale, DateFormat) {
        (NoticeLocale::EnUs, DateFormat::MonthDayYear)
    }

    fn header_synonyms(&self) -> &'static str {
        include_str!("imports/header_synonyms.tsv")
    }

    /// The first five digits of a ZIP or ZIP+4.
    fn normalize_postal_code(&self, _country: CountryCode, input: &str) -> Option<String> {
        let input = input.trim();
        let (zip, plus) = match input.split_once('-') {
            Some((zip, plus)) => (zip, Some(plus)),
            None if input.len() == 9 => input.split_at_checked(5).map(|(z, p)| (z, Some(p)))?,
            None => (input, None),
        };
        let digits = |part: &str, length| {
            part.len() == length && part.bytes().all(|byte| byte.is_ascii_digit())
        };
        (digits(zip, 5) && plus.is_none_or(|plus| digits(plus, 4))).then(|| zip.to_owned())
    }

    fn job_rule_files(&self) -> &'static JobRuleFiles {
        &JOB_RULE_FILES
    }

    fn job_rules(&self) -> &'static PackJobRules {
        &JOB_RULES
    }

    fn screening_channels(&self, _country: CountryCode) -> &'static [ChannelKind] {
        static CHANNELS: [ChannelKind; 2] = [ChannelKind::Sms, ChannelKind::Email];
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
            range_required: RangeRequired::BySubdivision,
            subdivisions: &PAY_TRANSPARENCY_SUBDIVISIONS,
            remote_requires_range: true,
            range_required_rule: Some("us.pay.range_required"),
            range_recommended_rule: None,
            subdivision_required_rule: Some("us.location.subdivision_required"),
        }
    }

    fn id(&self) -> PackId {
        PackId("us")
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
        if COUNTRIES.contains(&country) {
            &CONTRACT_TYPES
        } else {
            &[]
        }
    }

    fn subdivisions(&self, country: CountryCode) -> &'static [&'static str] {
        super::subdivisions_in(&SUBDIVISIONS, country)
    }

    fn tax_id_kinds(&self, country: CountryCode) -> &'static [TaxIdKind] {
        if COUNTRIES.contains(&country) {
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
        if !self.tax_id_kinds(country).contains(&kind) {
            return Err(TaxIdError::UnsupportedKind);
        }
        let digits = nine_digits(input)?;
        let formatted = if kind == TaxIdKind::EIN {
            validate_ein(&digits)?;
            format!("{}-{}", &digits[..2], &digits[2..])
        } else {
            validate_ssn(&digits)?;
            format!("{}-{}-{}", &digits[..3], &digits[3..5], &digits[5..])
        };
        Ok(TaxId::new(kind, country, digits, formatted))
    }
}

/// The normalized input when it is exactly 9 ASCII digits.
fn nine_digits(input: &str) -> Result<String, TaxIdError> {
    let normalized = super::normalize_tax_id(input);
    if normalized.len() == 9 && normalized.bytes().all(|b| b.is_ascii_digit()) {
        Ok(normalized)
    } else {
        Err(TaxIdError::InvalidFormat)
    }
}

fn validate_ein(digits: &str) -> Result<(), TaxIdError> {
    if ASSIGNED_EIN_PREFIXES.contains(&&digits[..2]) {
        Ok(())
    } else {
        Err(TaxIdError::InvalidValue)
    }
}

fn validate_ssn(digits: &str) -> Result<(), TaxIdError> {
    let area = &digits[..3];
    let group = &digits[3..5];
    let serial = &digits[5..];
    if area == "000" || area == "666" || area.starts_with('9') || group == "00" || serial == "0000"
    {
        Err(TaxIdError::InvalidValue)
    } else {
        Ok(())
    }
}
