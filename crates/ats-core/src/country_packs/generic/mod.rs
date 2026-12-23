//! The `generic` pack: every assigned country no other pack covers (spec §8).
//!
//! Its defaults are the country's ISO 4217 currency and distance unit from `countries.tsv`. The
//! organization tax ID is free text: 1 to 32 characters after normalization, `A`–`Z` and `0`–`9`
//! only, with no checksum. There is no person tax ID.

mod privacy;

use std::sync::LazyLock;

use super::job_rules::{self, JobRuleFiles, PackJobRules, PayTransparencyRule, RuleFile};
use super::privacy::PrivacyProfile;
use super::{
    ContractType, CountryCode, CountryPack, EmploymentType, PackId, PhonePlan, TaxId, TaxIdError, TaxIdKind,
    TaxIdSubject, dedicated_packs,
};
use crate::jobs::JobLanguage;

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
static PHONE_PLANS: LazyLock<std::collections::BTreeMap<CountryCode, super::phone::PhonePlan>> =
    LazyLock::new(|| {
        super::phone::parse("generic/phone.tsv", include_str!("phone.tsv"), &COUNTRIES)
    });

pub(super) struct GenericPack;

impl CountryPack for GenericPack {
    fn job_rule_files(&self) -> &'static JobRuleFiles {
        &JOB_RULE_FILES
    }

    fn job_rules(&self) -> &'static PackJobRules {
        &JOB_RULES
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
