//! The job preferences staff record for a candidate (talent pool spec §5.3, §7.4): the desired
//! pay and contract types. They are personal data, stated by a person and never inferred.

use std::fmt;

use crate::business_units::FieldIssue;
use crate::country_packs::{CountryCode, CountryPackRegistry, Currency};
use crate::jobs::{MAX_SALARY_MINOR_UNITS, SalaryPeriod};

/// The most contract types one candidate holds; the table's `CHECK` enforces it too.
const MAX_CONTRACT_TYPES: usize = 10;

/// The pay the candidate wants at least.
#[derive(Clone, PartialEq, Eq)]
pub struct DesiredPay {
    /// Minor units of `currency`.
    pub min_cents: i64,
    /// ISO 4217, from the committed table.
    pub currency: String,
    pub period: SalaryPeriod,
}

/// What a candidate wants. The default states nothing.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct JobPreferences {
    pub desired_pay: Option<DesiredPay>,
    /// Contract type IDs of the candidate's Country Pack.
    pub contract_types: Vec<String>,
}

impl fmt::Debug for JobPreferences {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Personal data: never in a log line or a panic message.
        f.write_str("JobPreferences([REDACTED])")
    }
}

impl JobPreferences {
    /// Checks the preferences of a candidate whose contract types come from the pack of
    /// `country` (the candidate's country, else the unit's), and drops repeated contract types.
    /// A type already in `stored` stays accepted after a change of country: a person stated it.
    pub fn validate(
        mut self,
        country: CountryCode,
        stored: &[String],
    ) -> Result<Self, Vec<FieldIssue>> {
        let mut issues = Vec::new();
        if self.desired_pay.as_ref().is_some_and(|pay| {
            !(0..=MAX_SALARY_MINOR_UNITS).contains(&pay.min_cents)
                || Currency::parse(&pay.currency).is_none()
        }) {
            issues.push(FieldIssue {
                pointer: "/job_preferences/desired_pay",
                code: "job_preferences.pay_invalid",
                message: "Enter a pay of zero or more, within the limit, in a known currency.",
            });
        }
        let known = CountryPackRegistry::contract_types(country);
        let mut types: Vec<String> = Vec::new();
        for id in self.contract_types {
            if !known.iter().any(|kind| kind.id == id) && !stored.contains(&id) {
                issues.push(FieldIssue {
                    pointer: "/job_preferences/contract_types",
                    code: "job_preferences.contract_type_not_in_pack",
                    message: "Choose contract types of the candidate's country.",
                });
                break;
            }
            if !types.contains(&id) {
                types.push(id);
            }
        }
        if types.len() > MAX_CONTRACT_TYPES {
            issues.push(FieldIssue {
                pointer: "/job_preferences/contract_types",
                code: "job_preferences.contract_types_too_many",
                message: "Use at most 10 contract types.",
            });
        }
        self.contract_types = types;
        if issues.is_empty() {
            Ok(self)
        } else {
            Err(issues)
        }
    }
}
