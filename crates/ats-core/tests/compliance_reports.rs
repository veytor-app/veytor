//! ATS-002 S10 AC 1, 2, 3, 6 and REL-01: the data of the compliance export packs
//! (`privacy::reports`, spec §7.9), read in the Community workspace, against a seeded
//! organization, as a role that cannot bypass row-level security.
//!
//! - The `dpo` data: the request register and its deadline adherence, the consent ledger totals
//!   per purpose and notice version, the erasure rows, and the retention setting of each unit.
//! - The `eu_ai_act` data: the chain verification and its head, the log of the period, the
//!   inventory, the share of evaluations with a review request and its outcomes, and the AI
//!   notice versions.
//! - A period is half-open, a unit filter narrows every list, another organization's rows never
//!   appear, and no report holds a candidate's PII, a request's message or response.
//! - Every query of `repo::reports` ran and filters on the organization.

use ats_core::db;
use ats_core::privacy::audit::{Actor, AuditAction, AuditFilter};
use ats_core::privacy::reports::{self, Verification, Window};
use ats_core::repo;
use ats_core::testing::compliance::{ComplianceSeed, PII, at, seed};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

use ats_core::db::DbError;
use ats_core::privacy::ai_audit::{AiAuditEntry, ChainReport};
use ats_core::privacy::reports::RetentionSetting;
use ats_core::repo::reports::{
    AdherenceRow, ConsentTotalsRow, ErasureEventRow, InventoryRow, RegisterRow, ReviewOutcomeRow,
};
use ats_core::tenancy::TenantTx;
use futures_util::TryStreamExt;

/// The erasures and retention anonymizations of the period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErasureData {
    /// Rows per action (`erasure.scheduled`, `erasure.completed`, `retention.anonymized`).
    pub counts: Vec<(String, u64)>,
    pub events: Vec<ErasureEventRow>,
}

/// What the `dpo` pack reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DpoData {
    /// The requests created in the period, oldest first.
    pub requests: Vec<RegisterRow>,
    /// Deadline adherence per kind of request.
    pub adherence: Vec<AdherenceRow>,
    /// Consent ledger rows per purpose and notice version.
    pub consents: Vec<ConsentTotalsRow>,
    pub erasures: ErasureData,
    /// Every unit of the organization, or the one named.
    pub retention: Vec<RetentionSetting>,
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
    pub entries: Vec<AiAuditEntry>,
    pub inventory: Vec<InventoryRow>,
    pub review: ReviewData,
    /// The notice versions shown for the AI purposes, with the consent rows they produced.
    pub ai_notice_versions: Vec<ConsentTotalsRow>,
}

async fn collect_dpo(
    tx: &mut TenantTx,
    window: Window,
    now: Timestamp,
) -> Result<DpoData, DbError> {
    Ok(DpoData {
        requests: reports::request_register(window)
            .fetch(tx)
            .try_collect()
            .await?,
        adherence: reports::request_adherence(window, now)
            .fetch(tx)
            .try_collect()
            .await?,
        consents: reports::consent_totals(window)
            .fetch(tx)
            .try_collect()
            .await?,
        erasures: ErasureData {
            counts: reports::erasure_counts(window)
                .fetch(tx)
                .try_collect()
                .await?,
            events: reports::erasure_events(window)
                .fetch(tx)
                .try_collect()
                .await?,
        },
        retention: retention_settings(tx, window.unit).await?,
    })
}

async fn retention_settings(
    tx: &mut TenantTx,
    unit: Option<ats_core::ids::BusinessUnitId>,
) -> Result<Vec<RetentionSetting>, DbError> {
    reports::retention_units(unit)
        .fetch(tx)
        .and_then(|row| std::future::ready(reports::retention_setting(row)))
        .try_collect()
        .await
}

async fn eu_ai_act(
    tx: &mut TenantTx,
    window: Window,
    now: Timestamp,
    verification: Verification,
) -> Result<EuAiActData, DbError> {
    let chain = reports::verify_chain(tx, now, verification).await?;
    let share = reports::ai_review_share(tx, window).await?;
    Ok(EuAiActData {
        chain,
        entries: reports::ai_log(window).fetch(tx).try_collect().await?,
        inventory: reports::ai_inventory(window)
            .fetch(tx)
            .try_collect()
            .await?,
        review: ReviewData {
            evaluations: share.evaluations,
            with_review_request: share.with_review_request,
            share_basis_points: reports::share_basis_points(
                share.with_review_request,
                share.evaluations,
            ),
            outcomes: reports::ai_review_outcomes(window)
                .fetch(tx)
                .try_collect()
                .await?,
        },
        ai_notice_versions: reports::consent_totals(window)
            .fetch(tx)
            .try_filter(|row| std::future::ready(reports::is_ai_notice(row)))
            .try_collect()
            .await?,
    })
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    acme: ComplianceSeed,
    globex: ComplianceSeed,
}

async fn world() -> World {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let acme = seed(&pool, "acme").await;
    let globex = seed(&pool, "globex").await;
    World {
        _db: test_db,
        pool,
        acme,
        globex,
    }
}

fn december() -> Window {
    Window {
        from: at(1, 0),
        to: "2027-01-01T00:00:00Z".parse().unwrap(),
        unit: None,
    }
}

fn now() -> Timestamp {
    "2026-12-31T00:00:00Z".parse().unwrap()
}

fn verification() -> Verification {
    Verification {
        actor: Actor::System,
        trace_id: None,
    }
}

#[tokio::test]
async fn the_dpo_data_reports_the_register_the_ledger_the_erasures_and_the_retention() {
    let w = world().await;
    let mut tx = testing::tenant_tx(&w.pool, w.acme.organization).await;
    let data = collect_dpo(&mut tx, december(), now()).await.unwrap();
    tx.commit().await.unwrap();

    // The register: six requests, oldest first.
    assert_eq!(data.requests.len(), 6);
    let created: Vec<_> = data.requests.iter().map(|row| row.created_at).collect();
    assert!(created.windows(2).all(|pair| pair[0] <= pair[1]));

    // Adherence per kind, as of 2026-12-31.
    let adherence: Vec<_> = data
        .adherence
        .iter()
        .map(|row| {
            (
                row.kind.as_str(),
                row.total,
                row.resolved_on_time,
                row.resolved_late,
                row.unresolved_overdue,
                row.unresolved_within_deadline,
            )
        })
        .collect();
    assert_eq!(
        adherence,
        [
            ("dispute", 1, 0, 0, 0, 1),
            ("erasure", 1, 0, 1, 0, 0),
            ("export", 1, 1, 0, 0, 0),
            ("human_review", 3, 2, 0, 1, 0),
        ]
    );

    // The ledger: per purpose and notice version.
    let ledger: Vec<_> = data
        .consents
        .iter()
        .map(|row| {
            (
                row.purpose.as_str(),
                row.notice_pack_id.as_str(),
                row.notice_version,
                row.granted,
                row.withdrawn,
                row.expired,
            )
        })
        .collect();
    assert_eq!(
        ledger,
        [
            ("ai_scoring", "generic", 1, 2, 0, 0),
            ("ai_scoring", "generic", 2, 1, 1, 0),
            ("interview_recording", "generic", 1, 1, 0, 0),
            ("talent_pool", "generic", 1, 1, 0, 1),
        ]
    );

    // The erasures.
    assert_eq!(
        data.erasures.counts,
        [
            ("erasure.completed".to_owned(), 1),
            ("erasure.scheduled".to_owned(), 1),
            ("retention.anonymized".to_owned(), 1),
        ]
    );
    let events: Vec<_> = data
        .erasures
        .events
        .iter()
        .map(|event| (event.action.as_str(), event.candidate_id, event.objects))
        .collect();
    assert_eq!(
        events,
        [
            ("erasure.scheduled", Some(w.acme.cy.as_uuid()), 0),
            ("erasure.completed", Some(w.acme.cy.as_uuid()), 2),
            ("retention.anonymized", Some(w.acme.dee.as_uuid()), 0),
        ]
    );

    // The retention settings: unit A keeps 500 days of its own setting, unit B the pack default.
    assert_eq!(data.retention.len(), 2);
    let a = data
        .retention
        .iter()
        .find(|unit| unit.business_unit_id == w.acme.unit_a)
        .unwrap();
    assert_eq!(a.own_days, Some(500));
    assert_eq!(
        a.effective_days,
        500.clamp(a.min_days, a.max_days).max(a.legal_hold_days)
    );
    let b = data
        .retention
        .iter()
        .find(|unit| unit.business_unit_id == w.acme.unit_b)
        .unwrap();
    assert_eq!(b.own_days, None);
    assert_eq!(b.country_code, "DE");
    assert_eq!(b.effective_days, b.default_days.max(b.legal_hold_days));
}

#[tokio::test]
async fn the_eu_ai_act_data_reports_the_chain_the_log_the_inventory_and_the_reviews() {
    let w = world().await;
    let mut tx = testing::tenant_tx(&w.pool, w.acme.organization).await;
    let data = eu_ai_act(&mut tx, december(), now(), verification())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    // The chain of the whole organization verifies, and its head is the last entry's.
    assert!(data.chain.verified);
    assert_eq!(data.chain.entries, 4);
    assert_eq!(data.chain.head.chain_seq, 4);
    assert_eq!(data.entries.len(), 4);
    let ids: Vec<_> = data.entries.iter().map(|entry| entry.id).collect();
    assert_eq!(ids, w.acme.entries);
    let last = data.entries.last().unwrap();
    assert_eq!(last.row_hash, data.chain.head.row_hash);

    // One feature, one model.
    assert_eq!(data.inventory.len(), 1);
    assert_eq!(data.inventory[0].evaluations, 4);
    assert_eq!(data.inventory[0].feature, "test.score");

    // Three of the four evaluations have a review request, one of each outcome.
    assert_eq!(data.review.evaluations, 4);
    assert_eq!(data.review.with_review_request, 3);
    assert_eq!(data.review.share_basis_points, 7500);
    let outcomes: Vec<_> = data
        .review
        .outcomes
        .iter()
        .map(|row| (row.status.as_str(), row.resolution.as_deref(), row.total))
        .collect();
    assert_eq!(
        outcomes,
        [
            ("completed", Some("changed"), 1),
            ("open", None, 1),
            ("rejected", None, 1),
        ]
    );

    // Only the AI purposes' notices.
    let notices: Vec<_> = data
        .ai_notice_versions
        .iter()
        .map(|row| (row.purpose.as_str(), row.notice_version))
        .collect();
    assert_eq!(
        notices,
        [
            ("ai_scoring", 1),
            ("ai_scoring", 2),
            ("interview_recording", 1),
        ]
    );

    // The run is recorded like any other verification.
    let mut tx = testing::tenant_tx(&w.pool, w.acme.organization).await;
    let rows = repo::audit_logs::list(
        &mut tx,
        &AuditFilter {
            action: Some(AuditAction::AiAuditChainVerified),
            ..AuditFilter::default()
        },
        None,
        10,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn a_period_is_half_open_and_a_unit_filter_narrows_every_list() {
    let w = world().await;
    // Entries at 12-03 09:00, 12-04, 12-05, 12-06: [12-04 09:00, 12-06 09:00) has two.
    let window = Window {
        from: at(4, 9),
        to: at(6, 9),
        unit: None,
    };
    let mut tx = testing::tenant_tx(&w.pool, w.acme.organization).await;
    let data = eu_ai_act(&mut tx, window, now(), verification())
        .await
        .unwrap();
    assert_eq!(data.entries.len(), 2);
    let seqs: Vec<_> = data.entries.iter().map(|entry| entry.chain_seq).collect();
    assert_eq!(seqs, [2, 3]);
    // The chain is the whole organization's, whatever the period.
    assert_eq!(data.chain.entries, 4);

    // Unit B only.
    let unit_b = Window {
        unit: Some(w.acme.unit_b),
        ..december()
    };
    let data = eu_ai_act(&mut tx, unit_b, now(), verification())
        .await
        .unwrap();
    assert_eq!(data.entries.len(), 1);
    assert_eq!(data.inventory[0].evaluations, 1);
    assert_eq!(data.review.evaluations, 1);
    assert_eq!(data.review.with_review_request, 1);
    let dpo = collect_dpo(&mut tx, unit_b, now()).await.unwrap();
    assert_eq!(dpo.requests.len(), 1);
    assert_eq!(dpo.retention.len(), 1);
    assert_eq!(dpo.retention[0].business_unit_id, w.acme.unit_b);
    assert_eq!(dpo.erasures.events.len(), 1);
    assert!(dpo.consents.iter().all(|row| row.granted == 1));

    // A period with nothing in it is empty, not an error.
    let empty = Window {
        from: "2025-01-01T00:00:00Z".parse().unwrap(),
        to: "2025-02-01T00:00:00Z".parse().unwrap(),
        unit: None,
    };
    let data = eu_ai_act(&mut tx, empty, now(), verification())
        .await
        .unwrap();
    assert_eq!(data.entries.len(), 0);
    assert_eq!(data.review.share_basis_points, 0);
    let dpo = collect_dpo(&mut tx, empty, now()).await.unwrap();
    assert!(dpo.requests.is_empty() && dpo.adherence.is_empty());
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn another_organizations_rows_never_appear() {
    let w = world().await;
    let mut tx = testing::tenant_tx(&w.pool, w.acme.organization).await;
    let dpo = collect_dpo(&mut tx, december(), now()).await.unwrap();
    let ai = eu_ai_act(&mut tx, december(), now(), verification())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let own = w.acme.candidates();
    for candidate in w.globex.candidates() {
        assert!(!own.contains(&candidate));
    }
    let foreign: Vec<_> = w
        .globex
        .candidates()
        .into_iter()
        .map(|id| id.as_uuid())
        .collect();
    assert!(
        dpo.requests
            .iter()
            .all(|row| !foreign.contains(&row.candidate_id))
    );
    assert!(
        dpo.erasures
            .events
            .iter()
            .all(|row| row.candidate_id.is_none_or(|id| !foreign.contains(&id)))
    );
    assert!(
        dpo.retention
            .iter()
            .all(|unit| unit.business_unit_id != w.globex.unit_a
                && unit.business_unit_id != w.globex.unit_b)
    );
    assert!(
        ai.entries
            .iter()
            .all(|entry| !foreign.contains(&entry.candidate_id.as_uuid()))
    );
    assert_eq!(ai.chain.entries, 4);
    // A unit of another organization names nothing.
    let mut tx = testing::tenant_tx(&w.pool, w.acme.organization).await;
    let foreign_unit = Window {
        unit: Some(w.globex.unit_a),
        ..december()
    };
    assert!(
        collect_dpo(&mut tx, foreign_unit, now())
            .await
            .unwrap()
            .requests
            .is_empty()
    );
    assert_eq!(
        eu_ai_act(&mut tx, foreign_unit, now(), verification())
            .await
            .unwrap()
            .entries
            .len(),
        0
    );
    assert!(
        retention_settings(&mut tx, Some(w.globex.unit_a))
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn no_report_holds_candidate_pii_a_message_or_a_response() {
    let w = world().await;
    let mut tx = testing::tenant_tx(&w.pool, w.acme.organization).await;
    let dpo = collect_dpo(&mut tx, december(), now()).await.unwrap();
    let ai = eu_ai_act(&mut tx, december(), now(), verification())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let text = format!("{dpo:?} {ai:?}");
    for pii in PII
        .iter()
        .chain(["a private message", "a private response", "private quote"].iter())
    {
        assert!(!text.contains(pii), "{pii} is in a report");
    }
}

/// REL-01: every query of the module ran above and filters on the organization.
#[tokio::test]
async fn every_report_query_filters_on_the_organization() {
    let w = world().await;
    let mut tx = testing::tenant_tx(&w.pool, w.acme.organization).await;
    collect_dpo(&mut tx, december(), now()).await.unwrap();
    eu_ai_act(&mut tx, december(), now(), verification())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let ran = testing::recorded_queries();
    for query in repo::reports::QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
        assert!(
            query.contains("/*tenant*/") && query.contains("organization_id = $1"),
            "no tenant filter:\n{query}"
        );
    }
}
