//! The data of the compliance export packs (consent and privacy spec §7.9; ADR 0004 §8).
//!
//! Each function reads through the caller's own [`TenantTx`] and returns plain values. The
//! Enterprise edition assembles them into a document and runs no SQL of its own; the data is
//! tested here, in the Community workspace.
//!
//! A report holds no personal data: candidates appear by ID only, and a request's message and
//! response, a candidate's name, and the AI evaluations are never read. A period is half-open:
//! `from` is included and `to` is not. Open the export transaction with repeatable-read
//! isolation so verification and all sections see the same snapshot.

use jiff::Timestamp;

use crate::candidates;
use crate::country_packs::{CountryCode, Purpose};
use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::privacy::ai_audit::{self, ChainReport};
use crate::privacy::audit::{Actor, TraceId};
use crate::repo::reports::{ConsentTotalsRow, RetentionUnitRow};
use crate::tenancy::TenantTx;

pub use crate::repo::reports::{
    Window, ai_inventory, ai_log, ai_review_outcomes, ai_review_share, consent_totals,
    erasure_counts, erasure_events, request_adherence, request_register, retention_units,
};

/// A unit's retention setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetentionSetting {
    pub business_unit_id: BusinessUnitId,
    pub country_code: String,
    /// The unit's own setting; `None` is the Country Pack default.
    pub own_days: Option<u32>,
    /// The pack's default, minimum, and maximum, and its legal hold, in days.
    pub default_days: u32,
    pub min_days: u32,
    pub max_days: u32,
    pub legal_hold_days: u32,
    /// What applies to a candidate who lives in the unit's own country.
    pub effective_days: u32,
    pub archived: bool,
}

/// Resolve the stored retention setting against the unit's Country Pack.
pub fn retention_setting(unit: RetentionUnitRow) -> Result<RetentionSetting, DbError> {
    let country = CountryCode::parse(&unit.country_code)
        .ok_or_else(|| DbError::Query("a business unit holds an unknown country code".into()))?;
    let profile = candidates::effective_profile(country, None);
    Ok(RetentionSetting {
        business_unit_id: unit.id,
        country_code: unit.country_code,
        own_days: unit.own_days,
        default_days: profile.retention.default_days(),
        min_days: profile.retention.min_days(),
        max_days: profile.retention.max_days(),
        legal_hold_days: profile.legal_hold_days,
        effective_days: candidates::retention_days(&profile, unit.own_days),
        archived: unit.archived,
    })
}

/// Who runs the chain verification of an `eu_ai_act` pack.
#[derive(Debug, Clone)]
pub struct Verification {
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
}

/// Whether `purpose` covers AI processing.
pub fn is_ai_purpose(purpose: Purpose) -> bool {
    matches!(purpose, Purpose::AiScoring | Purpose::InterviewRecording)
}

/// `part` of `whole` in basis points, rounded down; `0` when `whole` is `0`.
pub fn share_basis_points(part: u64, whole: u64) -> u32 {
    if whole == 0 {
        return 0;
    }
    u32::try_from(u128::from(part) * 10_000 / u128::from(whole)).unwrap_or(u32::MAX)
}

/// Whether a consent total reports an AI notice.
pub fn is_ai_notice(row: &ConsentTotalsRow) -> bool {
    Purpose::parse(&row.purpose).is_some_and(is_ai_purpose)
}

/// Verify the organization's whole chain and record `ai_audit.chain_verified`.
/// The caller counts the run toward the shared verification limit first.
pub async fn verify_chain(
    tx: &mut TenantTx,
    now: Timestamp,
    verification: Verification,
) -> Result<ChainReport, DbError> {
    ai_audit::verify_and_record(tx, verification.actor, verification.trace_id, now).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_rounds_down_and_an_empty_period_has_none() {
        assert_eq!(share_basis_points(0, 0), 0);
        assert_eq!(share_basis_points(1, 3), 3333);
        assert_eq!(share_basis_points(2, 3), 6666);
        assert_eq!(share_basis_points(3, 3), 10_000);
        assert_eq!(share_basis_points(u64::MAX, u64::MAX), 10_000);
    }

    proptest::proptest! {
        #[test]
        fn a_nonempty_review_share_is_rounded_down(whole in 1..=u64::MAX, sample in 0..=u64::MAX) {
            let part = sample.min(whole);
            let share = u128::from(share_basis_points(part, whole));
            let whole = u128::from(whole);
            let exact_numerator = u128::from(part) * 10_000;
            proptest::prop_assert!(share <= 10_000);
            proptest::prop_assert!(share * whole <= exact_numerator);
            proptest::prop_assert!((share + 1) * whole > exact_numerator);
        }
    }

    #[test]
    fn only_the_ai_purposes_are_ai_purposes() {
        assert!(is_ai_purpose(Purpose::AiScoring));
        assert!(is_ai_purpose(Purpose::InterviewRecording));
        assert!(!is_ai_purpose(Purpose::TalentPool));
    }
}
