//! Business unit rules (spec §5.2, §7.6): validating a unit's fields, with the Country Pack of
//! its country for the tax ID and the defaults. No country rule lives here: every one comes from
//! [`CountryPackRegistry`].

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::career_site::validate::https_url_is_safe;
use crate::country_packs::{CountryCode, CountryPackRegistry, DistanceUnit, is_known_currency};

/// The longest name, display name, and organization name, in characters.
pub const MAX_NAME_CHARS: usize = 120;

/// A unit's branding. Every member is optional (REL-02), and unknown members are rejected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrandingConfig {
    /// 1 to 120 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// `#RRGGBB`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
}

/// The longest company summary, in characters.
pub const MAX_SUMMARY_CHARS: usize = 1000;
/// The longest website URL, in characters.
pub const MAX_WEBSITE_URL_CHARS: usize = 512;

/// The business vertical of a unit (career builder spec §5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum IndustryVertical {
    TechStartup,
    LogisticsSupplyChain,
    Healthcare,
    RetailSupermarkets,
    BankingFintech,
    HrConsulting,
    EnergyUtilities,
    Education,
    ManufacturingIndustry,
    RealEstateConstruction,
    HospitalityTravel,
    CorporateServices,
    Other,
}

impl IndustryVertical {
    pub const ALL: [Self; 13] = [
        Self::TechStartup,
        Self::LogisticsSupplyChain,
        Self::Healthcare,
        Self::RetailSupermarkets,
        Self::BankingFintech,
        Self::HrConsulting,
        Self::EnergyUtilities,
        Self::Education,
        Self::ManufacturingIndustry,
        Self::RealEstateConstruction,
        Self::HospitalityTravel,
        Self::CorporateServices,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TechStartup => "tech_startup",
            Self::LogisticsSupplyChain => "logistics_supply_chain",
            Self::Healthcare => "healthcare",
            Self::RetailSupermarkets => "retail_supermarkets",
            Self::BankingFintech => "banking_fintech",
            Self::HrConsulting => "hr_consulting",
            Self::EnergyUtilities => "energy_utilities",
            Self::Education => "education",
            Self::ManufacturingIndustry => "manufacturing_industry",
            Self::RealEstateConstruction => "real_estate_construction",
            Self::HospitalityTravel => "hospitality_travel",
            Self::CorporateServices => "corporate_services",
            Self::Other => "other",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// A unit's fields as a request gives them, before validation. Missing `currency_code` and
/// `distance_unit` take the defaults of the country's pack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusinessUnitDraft {
    pub name: String,
    pub country_code: String,
    pub tax_id: Option<String>,
    pub currency_code: Option<String>,
    pub distance_unit: Option<DistanceUnit>,
    pub is_external_client: bool,
    pub branding_config: BrandingConfig,
    /// The controller's privacy contact shown in notices (consent and privacy spec §5.2).
    pub privacy_contact_email: Option<String>,
    /// The unit's retention after last activity, in days (consent and privacy spec §5.2). `None`
    /// is the Country Pack default.
    pub retention_days: Option<u32>,
    pub industry_vertical: Option<IndustryVertical>,
    /// What the company does, up to 1,000 characters.
    pub company_summary: Option<String>,
    pub website_url: Option<String>,
}

/// A validated unit, ready to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidBusinessUnit {
    /// Trimmed.
    pub name: String,
    pub country: CountryCode,
    /// Normalized by the country's pack.
    pub tax_id: Option<String>,
    pub currency_code: String,
    pub distance_unit: DistanceUnit,
    pub is_external_client: bool,
    pub branding_config: BrandingConfig,
    /// Trimmed and lowercased.
    pub privacy_contact_email: Option<String>,
    /// Inside the retention bounds of the unit's Country Pack.
    pub retention_days: Option<u32>,
    pub industry_vertical: Option<IndustryVertical>,
    /// What the company does, up to 1,000 characters.
    pub company_summary: Option<String>,
    pub website_url: Option<String>,
}

/// One invalid field: a JSON Pointer into the request body, a stable code for the frontend, and
/// an `en-US` message. Never the submitted value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldIssue {
    pub pointer: &'static str,
    pub code: &'static str,
    pub message: &'static str,
}

/// Trims `name` and checks it has 1 to 120 characters.
pub fn valid_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    let chars = trimmed.chars().count();
    (1..=MAX_NAME_CHARS)
        .contains(&chars)
        .then(|| trimmed.to_owned())
}

/// The issue for a name that [`valid_name`] rejects.
pub fn name_issue(pointer: &'static str) -> FieldIssue {
    FieldIssue {
        pointer,
        code: "name.invalid_length",
        message: "Enter 1 to 120 characters.",
    }
}

fn is_hex_color(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit)
}

/// Validates every field and reports every invalid one.
pub fn validate(draft: BusinessUnitDraft) -> Result<ValidBusinessUnit, Vec<FieldIssue>> {
    let mut issues = Vec::new();
    let name = valid_name(&draft.name);
    if name.is_none() {
        issues.push(name_issue("/name"));
    }
    let country = CountryCode::parse(&draft.country_code);
    if country.is_none() {
        issues.push(FieldIssue {
            pointer: "/country_code",
            code: "country_code.unknown",
            message: "Choose an officially assigned ISO 3166-1 alpha-2 country code.",
        });
    }
    if let Some(currency) = &draft.currency_code
        && !is_known_currency(currency)
    {
        issues.push(FieldIssue {
            pointer: "/currency_code",
            code: "currency_code.unknown",
            message: "Choose an ISO 4217 currency code.",
        });
    }
    let branding = &draft.branding_config;
    if branding
        .display_name
        .as_deref()
        .is_some_and(|value| valid_name(value).as_deref() != Some(value))
    {
        issues.push(FieldIssue {
            pointer: "/branding_config/display_name",
            code: "branding_config.display_name.invalid_length",
            message: "Enter 1 to 120 characters without leading or trailing spaces.",
        });
    }
    if branding
        .accent_color
        .as_deref()
        .is_some_and(|value| !is_hex_color(value))
    {
        issues.push(FieldIssue {
            pointer: "/branding_config/accent_color",
            code: "branding_config.accent_color.invalid_format",
            message: "Enter a color as #RRGGBB.",
        });
    }
    let privacy_contact_email = match draft.privacy_contact_email.as_deref() {
        None => None,
        Some(address) => {
            let valid = crate::auth::validate::email(address)
                .ok()
                .filter(|email| email.chars().count() <= crate::candidates::MAX_EMAIL_CHARS);
            if valid.is_none() {
                issues.push(FieldIssue {
                    pointer: "/privacy_contact_email",
                    code: "privacy_contact_email.invalid",
                    message: "Enter a valid email address.",
                });
            }
            valid
        }
    };
    if let (Some(country), Some(days)) = (country, draft.retention_days) {
        let bounds = CountryPackRegistry::privacy_profile(country).retention;
        if !(bounds.min_days()..=bounds.max_days()).contains(&days) {
            issues.push(FieldIssue {
                pointer: "/retention_days",
                code: "retention_days.out_of_range",
                message: "Enter a number of days inside the retention bounds of the unit's country.",
            });
        }
    }
    let company_summary = draft.company_summary.as_deref().map(str::trim);
    if let Some(summary) = company_summary {
        if !(1..=MAX_SUMMARY_CHARS).contains(&summary.chars().count()) {
            issues.push(FieldIssue {
                pointer: "/company_summary",
                code: "company_summary.invalid_length",
                message: "Enter 1 to 1,000 characters.",
            });
        }
        if summary
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r'))
        {
            issues.push(FieldIssue {
                pointer: "/company_summary",
                code: "company_summary.control_characters",
                message: "Remove control characters.",
            });
        }
    }
    if draft.website_url.as_deref().is_some_and(|url| {
        !url.starts_with("https://")
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
            || !https_url_is_safe(url, MAX_WEBSITE_URL_CHARS)
    }) {
        issues.push(FieldIssue {
            pointer: "/website_url",
            code: "website_url.invalid",
            message: "Enter an https:// address of up to 512 characters, without a user name.",
        });
    }
    let company_summary = company_summary.map(str::to_owned);
    let tax_id = match (country, &draft.tax_id) {
        (Some(country), Some(input)) => match validate_tax_id(country, input) {
            Ok(normalized) => Some(normalized),
            Err(issue) => {
                issues.push(issue);
                None
            }
        },
        _ => None,
    };
    let (Some(name), Some(country), true) = (name, country, issues.is_empty()) else {
        return Err(issues);
    };
    let defaults = CountryPackRegistry::for_country(country).defaults(country);
    Ok(ValidBusinessUnit {
        name,
        country,
        tax_id,
        currency_code: draft
            .currency_code
            .unwrap_or_else(|| defaults.currency_code.to_owned()),
        distance_unit: draft.distance_unit.unwrap_or(defaults.distance_unit),
        is_external_client: draft.is_external_client,
        branding_config: draft.branding_config,
        privacy_contact_email,
        retention_days: draft.retention_days,
        industry_vertical: draft.industry_vertical,
        company_summary,
        website_url: draft.website_url,
    })
}

/// Validates an organization tax ID of `country` with its pack and returns it normalized.
fn validate_tax_id(country: CountryCode, input: &str) -> Result<String, FieldIssue> {
    let pack = CountryPackRegistry::for_country(country);
    let result = match pack.organization_tax_id_kind(country) {
        Some(kind) => pack
            .validate_tax_id(country, kind, input)
            .map(|tax_id| tax_id.normalized().to_owned()),
        None => Err(crate::country_packs::TaxIdError::UnsupportedKind),
    };
    result.map_err(|err| FieldIssue {
        pointer: "/tax_id",
        code: err.code(),
        message: match err {
            crate::country_packs::TaxIdError::UnsupportedKind => {
                "This country has no organization tax ID."
            }
            crate::country_packs::TaxIdError::InvalidFormat => {
                "The tax ID does not have this country's format."
            }
            crate::country_packs::TaxIdError::InvalidChecksum => {
                "The tax ID check digits do not match."
            }
            crate::country_packs::TaxIdError::InvalidValue => {
                "The tax ID is not an assigned value."
            }
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(country: &str) -> BusinessUnitDraft {
        BusinessUnitDraft {
            name: "  Acme Brasil  ".to_owned(),
            country_code: country.to_owned(),
            tax_id: None,
            currency_code: None,
            distance_unit: None,
            is_external_client: false,
            branding_config: BrandingConfig::default(),
            privacy_contact_email: None,
            retention_days: None,
            industry_vertical: None,
            company_summary: None,
            website_url: None,
        }
    }

    #[test]
    fn retention_days_must_lie_inside_the_country_pack_bounds() {
        let with_days = |country: &str, days: u32| {
            validate(BusinessUnitDraft {
                retention_days: Some(days),
                industry_vertical: None,
                company_summary: None,
                website_url: None,
                ..draft(country)
            })
        };
        // `eu`: 30 to 730 days; `us`: 365 to 1095 days (consent and privacy spec §6.2).
        for (country, days) in [("DE", 30), ("DE", 730), ("US", 365), ("US", 1095)] {
            assert_eq!(with_days(country, days).unwrap().retention_days, Some(days));
        }
        for (country, days) in [
            ("DE", 29),
            ("DE", 731),
            ("US", 364),
            ("US", 1096),
            ("BR", 0),
        ] {
            let issues = with_days(country, days).unwrap_err();
            assert_eq!(
                issues
                    .iter()
                    .map(|issue| (issue.pointer, issue.code))
                    .collect::<Vec<_>>(),
                [("/retention_days", "retention_days.out_of_range")],
                "{country} {days}"
            );
        }
        assert_eq!(validate(draft("DE")).unwrap().retention_days, None);
    }

    #[test]
    fn missing_currency_and_distance_take_the_pack_defaults() {
        let br = validate(draft("BR")).unwrap();
        assert_eq!(br.name, "Acme Brasil");
        assert_eq!(
            (br.currency_code.as_str(), br.distance_unit),
            ("BRL", DistanceUnit::Km)
        );
        let us = validate(draft("US")).unwrap();
        assert_eq!(
            (us.currency_code.as_str(), us.distance_unit),
            ("USD", DistanceUnit::Mi)
        );
        let gb = validate(draft("GB")).unwrap();
        assert_eq!(
            (gb.currency_code.as_str(), gb.distance_unit),
            ("GBP", DistanceUnit::Mi)
        );
        let chosen = validate(BusinessUnitDraft {
            currency_code: Some("USD".to_owned()),
            distance_unit: Some(DistanceUnit::Mi),
            ..draft("BR")
        })
        .unwrap();
        assert_eq!(
            (chosen.currency_code.as_str(), chosen.distance_unit),
            ("USD", DistanceUnit::Mi)
        );
    }

    #[test]
    fn tax_ids_are_validated_and_normalized_by_the_country_pack() {
        let valid = validate(BusinessUnitDraft {
            tax_id: Some("11.222.333/0001-81".to_owned()),
            ..draft("BR")
        })
        .unwrap();
        assert_eq!(valid.tax_id.as_deref(), Some("11222333000181"));
        for (country, input, code) in [
            ("BR", "11.222.333/0001-82", "tax_id.invalid_checksum"),
            ("BR", "1122", "tax_id.invalid_format"),
            ("US", "00-1234567", "tax_id.invalid_value"),
        ] {
            let issues = validate(BusinessUnitDraft {
                tax_id: Some(input.to_owned()),
                ..draft(country)
            })
            .unwrap_err();
            assert_eq!(issues.len(), 1, "{country} {issues:?}");
            assert_eq!(issues[0].pointer, "/tax_id");
            assert_eq!(issues[0].code, code, "{country}");
            assert!(!issues[0].message.contains(input));
        }
    }

    #[test]
    fn every_invalid_field_is_reported() {
        let issues = validate(BusinessUnitDraft {
            name: "   ".to_owned(),
            country_code: "XX".to_owned(),
            tax_id: Some("1".to_owned()),
            currency_code: Some("EURO".to_owned()),
            distance_unit: None,
            is_external_client: false,
            branding_config: BrandingConfig {
                display_name: Some(" padded ".to_owned()),
                accent_color: Some("#12345G".to_owned()),
            },
            privacy_contact_email: Some("not an address".to_owned()),
            retention_days: None,
            industry_vertical: None,
            company_summary: None,
            website_url: None,
        })
        .unwrap_err();
        let codes: Vec<_> = issues.iter().map(|issue| issue.code).collect();
        assert_eq!(
            codes,
            [
                "name.invalid_length",
                "country_code.unknown",
                "currency_code.unknown",
                "branding_config.display_name.invalid_length",
                "branding_config.accent_color.invalid_format",
                "privacy_contact_email.invalid",
            ]
        );
        let long = "x".repeat(121);
        assert!(valid_name(&long).is_none());
        assert_eq!(valid_name(&"é".repeat(120)).unwrap().chars().count(), 120);
    }

    #[test]
    fn the_privacy_contact_is_trimmed_and_lowercased() {
        let valid = validate(BusinessUnitDraft {
            privacy_contact_email: Some(" Privacy@Acme.Example ".to_owned()),
            ..draft("DE")
        })
        .unwrap();
        assert_eq!(
            valid.privacy_contact_email.as_deref(),
            Some("privacy@acme.example")
        );
        assert_eq!(validate(draft("DE")).unwrap().privacy_contact_email, None);
    }

    #[test]
    fn branding_rejects_unknown_members_and_accepts_an_empty_object() {
        assert_eq!(
            serde_json::from_str::<BrandingConfig>("{}").unwrap(),
            BrandingConfig::default()
        );
        assert!(serde_json::from_str::<BrandingConfig>(r#"{"logo":"x"}"#).is_err());
        assert_eq!(
            serde_json::to_string(&BrandingConfig::default()).unwrap(),
            "{}"
        );
        assert!(is_hex_color("#a0B1c2"));
        assert!(!is_hex_color("a0B1c2"));
        assert!(!is_hex_color("#abc"));
    }

    #[test]
    fn the_company_fields_are_bounded_and_the_website_is_a_safe_https_url() {
        let codes = |summary: Option<String>, url: Option<String>| -> Vec<&'static str> {
            let mut input = draft("BR");
            input.tax_id = None;
            input.company_summary = summary;
            input.website_url = url;
            validate(input)
                .err()
                .unwrap_or_default()
                .into_iter()
                .map(|issue| issue.code)
                .collect()
        };
        assert!(
            codes(
                Some("é".repeat(1000)),
                Some("https://acme.example".to_owned())
            )
            .is_empty()
        );
        for summary in ["", "   "] {
            assert_eq!(
                codes(Some(summary.to_owned()), None),
                ["company_summary.invalid_length"]
            );
        }
        assert_eq!(
            codes(Some("é".repeat(1001)), None),
            ["company_summary.invalid_length"]
        );
        assert_eq!(
            codes(Some("a\0b".to_owned()), None),
            ["company_summary.control_characters"]
        );
        let long = format!("https://acme.example/{}", "a".repeat(512));
        for url in [
            "http://acme.example",
            "HTTPS://acme.example",
            " https://acme.example",
            "https://acme.example\n",
            "https://user:secret@acme.example",
            "https://acme.example/?next=javascript:alert(1)",
            "https://",
            long.as_str(),
        ] {
            assert_eq!(
                codes(None, Some(url.to_owned())),
                ["website_url.invalid"],
                "{url}"
            );
        }
    }
}
