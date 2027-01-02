//! The `generic` pack: every assigned country no other pack covers (spec §8).
//!
//! Its defaults are the country's ISO 4217 currency and distance unit from `countries.tsv`. The
//! organization tax ID is free text: 1 to 32 characters after normalization, `A`–`Z` and `0`–`9`
//! only, with no checksum. There is no person tax ID.

mod privacy;

use super::{Disclosure, disclosure_version};
use std::sync::LazyLock;

use super::business_calendar::NO_HOLIDAYS;
use super::job_rules::{self, JobRuleFiles, PackJobRules, PayTransparencyRule, RuleFile};
use super::messaging::{MessageFiles, MessageKind};
use super::privacy::NoticeLocale;
use super::privacy::PrivacyProfile;
use super::{
    BusinessCalendar, ContractType, CountryCode, CountryPack, EmploymentType, PackId, PhonePlan,
    TaxId, TaxIdError, TaxIdKind, TaxIdSubject, dedicated_packs,
};
use crate::jobs::JobLanguage;
use crate::messaging::ChannelKind;

pub(super) fn assessment_timing(locale: NoticeLocale, minutes: Option<u16>) -> String {
    match (locale, minutes) {
        (NoticeLocale::EnUs, Some(limit)) => format!("You have {limit} minutes."),
        (NoticeLocale::EnUs, None) => "You can answer until the invitation expires.".to_owned(),
        (NoticeLocale::PtBr, Some(limit)) => format!("Você tem {limit} minutos."),
        (NoticeLocale::PtBr, None) => "Você pode responder até o convite expirar.".to_owned(),
    }
}

impl TaxIdKind {
    /// A tax ID without a national rule.
    pub const TAX_ID: TaxIdKind = TaxIdKind::new("tax_id", "Tax ID", TaxIdSubject::Organization);
}

static KINDS: [TaxIdKind; 1] = [TaxIdKind::TAX_ID];

/// The longest free-text tax ID, after normalization.
const MAX_LEN: usize = 32;

/// Every assigned code that no dedicated pack covers.
static COUNTRIES: LazyLock<Vec<CountryCode>> = LazyLock::new(|| {
    CountryCode::all()
        .filter(|code| {
            !dedicated_packs()
                .iter()
                .any(|pack| pack.countries().contains(code))
        })
        .collect()
});

/// The contract types of a job in a country without a dedicated pack (job requisitions spec
/// §6.1). A new type is one more line.
static CONTRACT_TYPES: [ContractType; 5] = [
    ContractType {
        id: "full_time",
        label: "Full-time",
        employment_type: EmploymentType::FullTime,
    },
    ContractType {
        id: "part_time",
        label: "Part-time",
        employment_type: EmploymentType::PartTime,
    },
    ContractType {
        id: "temporary",
        label: "Temporary",
        employment_type: EmploymentType::Temporary,
    },
    ContractType {
        id: "contractor",
        label: "Contractor",
        employment_type: EmploymentType::Contractor,
    },
    ContractType {
        id: "internship",
        label: "Internship",
        employment_type: EmploymentType::Intern,
    },
];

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

static JOB_RULES: LazyLock<PackJobRules> =
    LazyLock::new(|| job_rules::parse(PackId("generic"), &JOB_RULE_FILES, None));

/// The baseline rules every pack includes: the generic pack's own.
pub(super) fn baseline_job_rules() -> &'static PackJobRules {
    &JOB_RULES
}

/// The pack's national phone plans (ADR 0010 section 2).
static CALENDARS: LazyLock<std::collections::BTreeMap<CountryCode, BusinessCalendar>> =
    LazyLock::new(|| {
        super::business_calendar::parse(
            "generic/outreach/holidays.tsv",
            include_str!("outreach/holidays.tsv"),
            &COUNTRIES,
        )
    });

static PHONE_PLANS: LazyLock<std::collections::BTreeMap<CountryCode, super::phone::PhonePlan>> =
    LazyLock::new(|| {
        super::phone::parse("generic/phone.tsv", include_str!("phone.tsv"), &COUNTRIES)
    });

pub(super) struct GenericPack;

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

impl CountryPack for GenericPack {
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

    fn pay_transparency(&self, _country: CountryCode) -> PayTransparencyRule {
        PayTransparencyRule::NONE
    }

    fn id(&self) -> PackId {
        PackId("generic")
    }

    fn countries(&self) -> &'static [CountryCode] {
        &COUNTRIES
    }

    fn phone_plan(&self, country: CountryCode) -> Option<PhonePlan> {
        PHONE_PLANS.get(&country).copied()
    }

    /// Drops the `1` that `WhatsApp` can still write after `+52` on a Mexican mobile. Mexico
    /// stopped dialling it in 2019, so no national number there is 11 digits starting with 1.
    fn canonical_mobile(&self, e164: &str) -> Option<String> {
        let national = e164.strip_prefix("+521")?;
        (national.len() == 10 && national.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| format!("+52{national}"))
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
        let normalized = super::normalize_tax_id(input);
        if normalized.is_empty()
            || normalized.len() > MAX_LEN
            || !normalized
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Err(TaxIdError::InvalidFormat);
        }
        Ok(TaxId::new(kind, country, normalized.clone(), normalized))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn jp() -> CountryCode {
        CountryCode::parse("JP").unwrap()
    }

    proptest! {
        #[test]
        fn free_text_of_1_to_32_letters_and_digits_passes(value in "[A-Za-z0-9]{1,32}") {
            let tax_id = GenericPack.validate_tax_id(jp(), TaxIdKind::TAX_ID, &value).unwrap();
            prop_assert_eq!(tax_id.normalized(), value.to_ascii_uppercase());
            let again = GenericPack.validate_tax_id(jp(), TaxIdKind::TAX_ID, tax_id.formatted());
            prop_assert_eq!(again.unwrap(), tax_id);
        }

        #[test]
        fn longer_values_fail(value in "[A-Z0-9]{33,64}") {
            prop_assert_eq!(
                GenericPack.validate_tax_id(jp(), TaxIdKind::TAX_ID, &value).unwrap_err(),
                TaxIdError::InvalidFormat
            );
        }
    }

    #[test]
    fn separators_are_removed_and_other_characters_fail() {
        let tax_id = GenericPack
            .validate_tax_id(jp(), TaxIdKind::TAX_ID, "t-123.456/7 8")
            .unwrap();
        assert_eq!(tax_id.normalized(), "T12345678");
        for input in ["", " - ", "AB_12", "A\u{e9}", "A\tB"] {
            assert_eq!(
                GenericPack
                    .validate_tax_id(jp(), TaxIdKind::TAX_ID, input)
                    .unwrap_err(),
                TaxIdError::InvalidFormat,
                "{input:?}"
            );
        }
    }

    #[test]
    fn a_mexican_mobile_written_with_the_old_1_takes_the_dialled_form() {
        let canonical = |number| GenericPack.canonical_mobile(number);
        assert_eq!(
            canonical("+5215512345678").as_deref(),
            Some("+525512345678")
        );
        for number in [
            "+525512345678",
            "+521551234567",
            "+52155123456789",
            "+521551234567a",
            "+5415512345678",
        ] {
            assert_eq!(canonical(number), None, "{number}");
        }
    }

    #[test]
    fn countries_of_other_packs_are_unsupported() {
        let us = CountryCode::parse("US").unwrap();
        assert!(GenericPack.tax_id_kinds(us).is_empty());
        assert_eq!(
            GenericPack
                .validate_tax_id(us, TaxIdKind::TAX_ID, "123")
                .unwrap_err(),
            TaxIdError::UnsupportedKind
        );
    }
}
