//! The `br` pack: Brazil (spec §8).
//!
//! - CNPJ (organization): 14 characters, `XX.XXX.XXX/XXXX-XX`. The first 12 are digits or, in
//!   the alphanumeric form issued since July 2026, uppercase letters; the last 2 are numeric
//!   check digits. Each character's value is its ASCII code minus 48, so a digit keeps its value
//!   and `A` is 17.
//! - CPF (person): 11 digits, `XXX.XXX.XXX-XX`, the last 2 being check digits.
//!
//! Both use the same mod-11 check digit: the weighted sum of the preceding characters modulo 11,
//! where a remainder `r` below 2 gives `0` and any other gives `11 - r`. A value whose characters
//! are all identical is rejected with `InvalidValue`, also when its check digits match (for
//! example `111.111.111-11`).

mod privacy;

use super::{Disclosure, disclosure_version};
use crate::imports::model::DateFormat;
use std::sync::LazyLock;

use super::business_calendar::NO_HOLIDAYS;
use super::job_rules::{self, JobRuleFiles, PackJobRules, PayTransparencyRule, RuleFile};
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
    /// Brazilian company registration number (Cadastro Nacional da Pessoa Jurídica).
    pub const CNPJ: TaxIdKind = TaxIdKind::new("cnpj", "CNPJ", TaxIdSubject::Organization);
    /// Brazilian individual taxpayer number (Cadastro de Pessoas Físicas).
    pub const CPF: TaxIdKind = TaxIdKind::new("cpf", "CPF", TaxIdSubject::Person);
}

static COUNTRIES: [CountryCode; 1] = [CountryCode("BR")];
static KINDS: [TaxIdKind; 2] = [TaxIdKind::CNPJ, TaxIdKind::CPF];

/// The weights of the CNPJ check digits: 2 to 9 from the right, repeating.
const CNPJ_WEIGHTS: [u32; 13] = [6, 5, 4, 3, 2, 9, 8, 7, 6, 5, 4, 3, 2];

/// The contract types of a Brazilian job (job requisitions spec §6.1). A new type is one more line.
static CONTRACT_TYPES: [ContractType; 5] = [
    ContractType {
        id: "clt",
        label: "CLT employment",
        employment_type: EmploymentType::FullTime,
    },
    ContractType {
        id: "pj",
        label: "Contractor company (PJ)",
        employment_type: EmploymentType::Contractor,
    },
    ContractType {
        id: "temporary",
        label: "Temporary work (Lei 6.019/1974)",
        employment_type: EmploymentType::Temporary,
    },
    ContractType {
        id: "internship",
        label: "Internship (Lei 11.788/2008)",
        employment_type: EmploymentType::Intern,
    },
    ContractType {
        id: "apprentice",
        label: "Apprenticeship (Lei 10.097/2000)",
        employment_type: EmploymentType::Other,
    },
];

/// The committed ISO 3166-2 subdivision list (job requisitions spec §5.5).
const SUBDIVISIONS_FILE: &str = include_str!("subdivisions.tsv");

static SUBDIVISIONS: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| super::subdivision_list("br/subdivisions.tsv", SUBDIVISIONS_FILE, &COUNTRIES));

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
        PackId("br"),
        &JOB_RULE_FILES,
        Some(super::generic::baseline_job_rules()),
    )
});

/// The pack's national phone plans (ADR 0010 section 2).
static CALENDARS: LazyLock<std::collections::BTreeMap<CountryCode, BusinessCalendar>> =
    LazyLock::new(|| {
        super::business_calendar::parse(
            "br/outreach/holidays.tsv",
            include_str!("outreach/holidays.tsv"),
            &COUNTRIES,
        )
    });

static PHONE_PLANS: LazyLock<std::collections::BTreeMap<CountryCode, super::phone::PhonePlan>> =
    LazyLock::new(|| super::phone::parse("br/phone.tsv", include_str!("phone.tsv"), &COUNTRIES));

pub(super) struct BrPack;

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

impl CountryPack for BrPack {
    fn import_defaults(&self) -> (NoticeLocale, DateFormat) {
        (NoticeLocale::PtBr, DateFormat::DayMonthYear)
    }

    fn header_synonyms(&self) -> &'static str {
        include_str!("imports/header_synonyms.tsv")
    }

    fn injection_phrases(&self) -> &'static [crate::resumes::authenticity::PhraseList] {
        &[crate::resumes::authenticity::PhraseList {
            phrases: include_str!("injection_phrases.pt-BR.tsv"),
            vectors: include_str!("injection_vectors.pt-BR.tsv"),
        }]
    }

    /// The eight digits of a CEP, stored as `NNNNN-NNN`.
    fn normalize_postal_code(&self, _country: CountryCode, input: &str) -> Option<String> {
        let input = input.trim();
        let digits: String = match input.split_once('-') {
            Some((head, tail)) if head.len() == 5 && tail.len() == 3 => format!("{head}{tail}"),
            Some(_) => return None,
            None => input.to_owned(),
        };
        (digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| format!("{}-{}", &digits[..5], &digits[5..]))
    }

    /// Inserts the ninth digit into a `+55` mobile written without it, as `WhatsApp` can
    /// report one: an area code, then 8 digits that start with 6 to 9.
    fn canonical_mobile(&self, e164: &str) -> Option<String> {
        let national = e164.strip_prefix("+55")?;
        if national.len() != 10 || !national.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let (area, subscriber) = national.split_at(2);
        matches!(subscriber.as_bytes()[0], b'6'..=b'9').then(|| format!("+55{area}9{subscriber}"))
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
            range_recommended_rule: Some("br.pay.range_recommended"),
            ..PayTransparencyRule::NONE
        }
    }

    fn id(&self) -> PackId {
        PackId("br")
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

    fn application_tax_id(&self, country: CountryCode) -> Option<TaxIdKind> {
        COUNTRIES.contains(&country).then_some(TaxIdKind::CPF)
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
        let normalized = super::normalize_tax_id(input);
        let formatted = if kind == TaxIdKind::CNPJ {
            validate_cnpj(&normalized)?;
            let n = &normalized;
            format!(
                "{}.{}.{}/{}-{}",
                &n[..2],
                &n[2..5],
                &n[5..8],
                &n[8..12],
                &n[12..]
            )
        } else {
            validate_cpf(&normalized)?;
            let n = &normalized;
            format!("{}.{}.{}-{}", &n[..3], &n[3..6], &n[6..9], &n[9..])
        };
        Ok(TaxId::new(kind, country, normalized, formatted))
    }
}

/// The mod-11 check digit of `values` with `weights` (the rightmost weights are used).
fn mod11_check_digit(values: &[u32], weights: &[u32]) -> u32 {
    let weights = &weights[weights.len() - values.len()..];
    let sum: u32 = values.iter().zip(weights).map(|(v, w)| v * w).sum();
    match sum % 11 {
        0 | 1 => 0,
        r => 11 - r,
    }
}

/// The two check digits of a CNPJ base: 12 character values.
pub(super) fn cnpj_check_digits(base: &[u32; 12]) -> [u32; 2] {
    let first = mod11_check_digit(base, &CNPJ_WEIGHTS);
    let mut with_first = base.to_vec();
    with_first.push(first);
    [first, mod11_check_digit(&with_first, &CNPJ_WEIGHTS)]
}

/// The two check digits of a CPF base: 9 digits, weighted 10 down to 2, then 11 down to 2.
pub(super) fn cpf_check_digits(base: &[u32; 9]) -> [u32; 2] {
    const WEIGHTS: [u32; 10] = [11, 10, 9, 8, 7, 6, 5, 4, 3, 2];
    let first = mod11_check_digit(base, &WEIGHTS);
    let mut with_first = base.to_vec();
    with_first.push(first);
    [first, mod11_check_digit(&with_first, &WEIGHTS)]
}

fn validate_cnpj(normalized: &str) -> Result<(), TaxIdError> {
    let bytes = normalized.as_bytes();
    if bytes.len() != 14
        || !bytes[..12]
            .iter()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        || !bytes[12..].iter().all(u8::is_ascii_digit)
    {
        return Err(TaxIdError::InvalidFormat);
    }
    let values: Vec<u32> = bytes.iter().map(|&b| u32::from(b - b'0')).collect();
    let base: [u32; 12] = values[..12].try_into().expect("12 values");
    if cnpj_check_digits(&base) != values[12..] {
        return Err(TaxIdError::InvalidChecksum);
    }
    reject_all_identical(bytes)
}

fn validate_cpf(normalized: &str) -> Result<(), TaxIdError> {
    let bytes = normalized.as_bytes();
    if bytes.len() != 11 || !bytes.iter().all(u8::is_ascii_digit) {
        return Err(TaxIdError::InvalidFormat);
    }
    let values: Vec<u32> = bytes.iter().map(|&b| u32::from(b - b'0')).collect();
    let base: [u32; 9] = values[..9].try_into().expect("9 values");
    if cpf_check_digits(&base) != values[9..] {
        return Err(TaxIdError::InvalidChecksum);
    }
    reject_all_identical(bytes)
}

/// Values such as `000.000.000-00` or `11.111.111/1111-11` are never assigned.
fn reject_all_identical(bytes: &[u8]) -> Result<(), TaxIdError> {
    if bytes.iter().all(|&b| b == bytes[0]) {
        Err(TaxIdError::InvalidValue)
    } else {
        Ok(())
    }
}
