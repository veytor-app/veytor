//! The data of the compliance export packs (consent and privacy spec §7.9; ADR 0004 §8).
//!
//! Each function reads through the caller's own [`TenantTx`] and returns plain values. The
//! Enterprise edition assembles them into a document and runs no SQL of its own; the data is
//! tested here, in the Community workspace.
//!
//! A report holds no personal data: candidates appear by ID only, and a request's message and
//! response, a candidate's name, and the AI evaluations are never read. A period is half-open:
//! `from` is included and `to` is not. A list is cut at [`MAX_ROWS`] rows and says so.

use jiff::Timestamp;

use crate::auth::permissions::BusinessUnitFilter;
use crate::candidates;
use crate::country_packs::{CountryCode, Purpose};
use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::privacy::ai_audit::{self, AiAuditEntry, ChainReport};
use crate::privacy::audit::{Actor, TraceId};
use crate::repo;
use crate::repo::reports::{
    AdherenceRow, ConsentTotalsRow, ErasureEventRow, InventoryRow, RegisterRow, ReviewOutcomeRow,
};
use crate::tenancy::TenantTx;

/// The most rows of one list a report carries.
pub const MAX_ROWS: u32 = 10_000;

/// The period and the unit a report covers.
pub use crate::repo::reports::Window;

/// A list cut at [`MAX_ROWS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capped<T> {
    pub items: Vec<T>,
    /// `true` when the period holds more rows than `items`.
    pub truncated: bool,
}

impl<T> Capped<T> {
    fn from_fetched(mut items: Vec<T>) -> Self {
        let truncated = items.len() > MAX_ROWS as usize;
        items.truncate(MAX_ROWS as usize);
        Self { items, truncated }
    }
}

const FETCH_LIMIT: i64 = MAX_ROWS as i64 + 1;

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

/// The erasures and retention anonymizations of the period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErasureData {
    /// Rows per action (`erasure.scheduled`, `erasure.completed`, `retention.anonymized`).
    pub counts: Vec<(String, u64)>,
    pub events: Capped<ErasureEventRow>,
}

/// What the `dpo` pack reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpoData {
    /// The requests created in the period, oldest first.
    pub requests: Capped<RegisterRow>,
    /// Deadline adherence per kind of request.
    pub adherence: Vec<AdherenceRow>,
    /// Consent ledger rows per purpose and notice version.
    pub consents: Vec<ConsentTotalsRow>,
    pub erasures: ErasureData,
    /// Every unit of the organization, or the one named.
    pub retention: Vec<RetentionSetting>,
}

/// The data of the `dpo` pack for `window`, as of `now`.
pub async fn dpo(tx: &mut TenantTx, window: Window, now: Timestamp) -> Result<DpoData, DbError> {
    let requests =
        Capped::from_fetched(repo::reports::request_register(tx, window, FETCH_LIMIT).await?);
    let adherence = repo::reports::request_adherence(tx, window, now).await?;
    let consents = repo::reports::consent_totals(tx, window).await?;
    let erasures = ErasureData {
        counts: repo::reports::erasure_counts(tx, window).await?,
        events: Capped::from_fetched(repo::reports::erasure_events(tx, window, FETCH_LIMIT).await?),
    };
    let retention = retention_settings(tx, window.unit).await?;
    Ok(DpoData {
        requests,
        adherence,
        consents,
        erasures,
        retention,
    })
}

/// The retention setting of every unit of the organization (archived ones too), or of `unit`.
pub async fn retention_settings(
    tx: &mut TenantTx,
    unit: Option<BusinessUnitId>,
) -> Result<Vec<RetentionSetting>, DbError> {
    let units = repo::business_units::list(tx, &BusinessUnitFilter::All, true).await?;
    units
        .into_iter()
        .filter(|candidate| unit.is_none_or(|wanted| wanted == candidate.id))
        .map(|candidate| {
            let country = CountryCode::parse(&candidate.country_code).ok_or_else(|| {
                DbError::Query("a business unit holds an unknown country code".into())
            })?;
            let profile = candidates::effective_profile(country, None);
            let archived = candidate.is_archived();
            Ok(RetentionSetting {
                business_unit_id: candidate.id,
                country_code: candidate.country_code,
                own_days: candidate.retention_days,
                default_days: profile.retention.default_days(),
                min_days: profile.retention.min_days(),
                max_days: profile.retention.max_days(),
                legal_hold_days: profile.legal_hold_days,
                effective_days: candidates::retention_days(&profile, candidate.retention_days),
                archived,
            })
        })
        .collect()
}

/// Who runs the chain verification of an `eu_ai_act` pack.
#[derive(Debug, Clone)]
pub struct Verification {
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
}

/// The human review requests about the period's AI evaluations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewData {
    /// The AI evaluations of the period.
    pub evaluations: u64,
    /// How many of them have a human review request.
    pub with_review_request: u64,
    /// `with_review_request` as a share of `evaluations`, in basis points (hundredths of a
    /// percent, rounded down); `0` when there are no evaluations.
    pub share_basis_points: u32,
    /// The requests by status and resolution.
    pub outcomes: Vec<ReviewOutcomeRow>,
}

/// What the `eu_ai_act` pack reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EuAiActData {
    /// The verification of the whole chain of the organization, as it stands now.
    pub chain: ChainReport,
    /// The period's entries in chain order.
    pub entries: Capped<AiAuditEntry>,
    /// How many entries the period holds.
    pub entries_total: u64,
    pub inventory: Vec<InventoryRow>,
    pub review: ReviewData,
    /// The notice versions shown for the AI purposes, with the consent rows they produced.
    pub ai_notice_versions: Vec<ConsentTotalsRow>,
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

/// The data of the `eu_ai_act` pack for `window`. It verifies the organization's whole chain
/// and records `ai_audit.chain_verified`, like `POST /v1/ai-audit-logs/verify`: the caller counts
/// the run toward the verification limit first.
pub async fn eu_ai_act(
    tx: &mut TenantTx,
    window: Window,
    now: Timestamp,
    verification: Verification,
) -> Result<EuAiActData, DbError> {
    let chain =
        ai_audit::verify_and_record(tx, verification.actor, verification.trace_id, now).await?;
    let entries = repo::reports::ai_log(tx, window, FETCH_LIMIT)
        .await?
        .into_iter()
        .map(|row| AiAuditEntry::from_row(row.row, row.has_payload))
        .collect();
    let entries_total = repo::reports::ai_log_count(tx, window).await?;
    let inventory = repo::reports::ai_inventory(tx, window).await?;
    let share = repo::reports::ai_review_share(tx, window).await?;
    let outcomes = repo::reports::ai_review_outcomes(tx, window).await?;
    let ai_notice_versions = repo::reports::consent_totals(tx, window)
        .await?
        .into_iter()
        .filter(|row| Purpose::parse(&row.purpose).is_some_and(is_ai_purpose))
        .collect();
    Ok(EuAiActData {
        chain,
        entries: Capped::from_fetched(entries),
        entries_total,
        inventory,
        review: ReviewData {
            evaluations: share.evaluations,
            with_review_request: share.with_review_request,
            share_basis_points: share_basis_points(share.with_review_request, share.evaluations),
            outcomes,
        },
        ai_notice_versions,
    })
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

    #[test]
    fn a_list_over_the_cap_is_cut_and_says_so() {
        let full = Capped::from_fetched((0..MAX_ROWS).collect::<Vec<_>>());
        assert!(!full.truncated);
        let over = Capped::from_fetched((0..=MAX_ROWS).collect::<Vec<_>>());
        assert!(over.truncated);
        assert_eq!(over.items.len(), MAX_ROWS as usize);
    }

    #[test]
    fn only_the_ai_purposes_are_ai_purposes() {
        assert!(is_ai_purpose(Purpose::AiScoring));
        assert!(is_ai_purpose(Purpose::InterviewRecording));
        assert!(!is_ai_purpose(Purpose::TalentPool));
    }
}
