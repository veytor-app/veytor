//! ATS-002 S5 on a real PostgreSQL 17 database, as a role that cannot bypass row-level security,
//! with the gateway's fake provider and a manual clock. No test sleeps: in-flight calls stop on
//! the fake's gate, and lock waits are observed in `pg_locks`.
//!
//! - AC 1, 2: the test feature scores a candidate through the three steps of spec §7.2.
//! - AC 4: a withdrawal, or a withdrawal and a new grant, committed while the call is in flight
//!   discards the result: no result, no audit row, one `ai.discarded_consent_changed`.
//! - AC 5: a proof is refused in another transaction; `complete_for_candidate` refuses a ticket
//!   of another organization or candidate; the insert trigger refuses an audit row whose consent
//!   is not the latest grant.
//! - AC 6 (core part): no active consent means no gateway call and `ai.skipped_no_consent`.
//! - AC 7 (vector): the encoding of a fixed row matches the committed test vector.
//! - AC 8: concurrent appends in one organization keep one valid chain; an append in another
//!   organization does not wait for them. An append that commits while verification runs is not
//!   a broken chain; a head moved back behind committed rows, or removed, is.
//! - AC 11: the input digest matches the original inputs and not changed ones while the salt
//!   exists; verification cannot tell; after erasure nothing can be compared.
//! - AC 13 and REL-01: every query of `repo::ai_audit` filters on the organization (and the unit
//!   and candidate where it names one), proven with row-level security open.

use ats_core::ai::ProviderKind;
use ats_core::ids::ConsentId;
use ats_core::privacy::ai_audit::{
    ComputedEntry, NewScoreEntry, ScoreComponents, ScoreEmbeddings, TalentSearchKind,
    TalentSearchWeights, WeightedCriterion, Weights,
};
use sqlx::migrate::Migrator;
use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    AiCallContext, CandidateCallError, CandidateRequest, Clock, FakeProvider, FakeStep,
    ManualClock, NoFurtherCheck,
};
use ats_core::auth::OrgRole;
use ats_core::country_packs::{CountryCode, Purpose};
use ats_core::db;
use ats_core::ids::{AiAuditEntryId, BusinessUnitId, CandidateId, OrganizationId};
use ats_core::privacy::ExportAudience;
use ats_core::privacy::ai_audit::{
    self, AiAuditFilter, AppendError, ChainRow, InputComparison, NewAiAuditEntry,
};
use ats_core::privacy::ai_inputs;
use ats_core::privacy::audit::{Actor, AuditAction, AuditFilter};
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::export::{Caller, ExportFor};
use ats_core::privacy::guard::{ConsentError, ConsentProof, require_active_consent};
use ats_core::privacy::registry::{
    CandidateDataProvider, CandidateRef, CurrentKeys, ExportContext, PROVIDERS,
};
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use ats_core::testing::ai_feature::{
    self, FEATURE, ScoreOutcome, ScoringFeature, append_consent, fake_gateway,
    try_insert_ai_audit_row,
};
use ats_core::testing::notice_minimums::raised_min_notice_version;
use ats_core::testing::{self, TestDatabase};
use ats_core::{auth, portal};
use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Notify;

/// A bound on waits for work that normally finishes in milliseconds; never a delay.
const BOUND: Duration = Duration::from_secs(60);

const PARSE_ID: uuid::Uuid = uuid::Uuid::from_u128(0x0189_0000_0000_7000_8000_0000_0000_0001);

fn start() -> Timestamp {
    "2026-12-07T09:00:00Z".parse().unwrap()
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    other: CandidateId,
    clock: Arc<ManualClock>,
    fake: Arc<FakeProvider>,
    feature: ScoringFeature,
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (superuser, bypass): (bool, bool) =
        sqlx::query_as("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !superuser && !bypass,
        "run as a role that cannot bypass RLS"
    );
    pool
}

async fn organization(
    pool: &PgPool,
    slug: &str,
) -> (OrganizationId, BusinessUnitId, CandidateId, CandidateId) {
    let (org, unit) = testing::create_organization(pool, slug).await;
    let user = testing::insert_user(
        pool,
        org,
        &format!("owner@{slug}.test"),
        OrgRole::Owner,
        None,
    )
    .await;
    let candidate = testing::insert_candidate(
        pool,
        org,
        unit,
        user,
        "Ana Souza",
        &format!("ana@{slug}.test"),
        start(),
    )
    .await;
    let other = testing::insert_candidate(
        pool,
        org,
        unit,
        user,
        "Bo Lima",
        &format!("bo@{slug}.test"),
        start(),
    )
    .await;
    (org, unit, candidate, other)
}

async fn world() -> World {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    world_on(test_db, pool).await
}

async fn world_on(test_db: TestDatabase, pool: PgPool) -> World {
    let (org, unit, candidate, other) = organization(&pool, "acme").await;
    // The gateway's request timeout never fires: a call held on the fake's gate stays in flight.
    let clock = Arc::new(
        ManualClock::new(start()).holding(ats_core::ai::GatewaySettings::default().request_timeout),
    );
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for(
        ai_feature::LLM_PURPOSE,
        json!({ "score": 80, "citations": ["Name: Ana Souza"] }),
    );
    let feature = ScoringFeature::new(
        pool.clone(),
        fake_gateway(fake.clone(), clock.clone()),
        clock.clone(),
    );
    World {
        _db: test_db,
        pool,
        org,
        unit,
        candidate,
        other,
        clock,
        fake,
        feature,
    }
}

impl World {
    async fn consent(
        &self,
        candidate: CandidateId,
        action: ConsentAction,
    ) -> ats_core::privacy::consents::ConsentRecord {
        append_consent(
            &self.pool,
            self.org,
            self.unit,
            candidate,
            Purpose::AiScoring,
            action,
            1,
            None,
            self.clock.now(),
        )
        .await
    }

    async fn score(&self, candidate: CandidateId) -> ScoreOutcome {
        self.feature
            .score(self.org, self.unit, candidate, Actor::System)
            .await
            .expect("score")
    }

    async fn actions(&self, action: AuditAction) -> Vec<Value> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let rows = repo::audit_logs::list(
            &mut tx,
            &AuditFilter {
                action: Some(action),
                ..AuditFilter::default()
            },
            None,
            100,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        rows.into_iter().map(|row| row.details).collect()
    }

    async fn entries(&self) -> Vec<ai_audit::AiAuditEntry> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let entries = ai_audit::list(&mut tx, AiAuditFilter::default(), None, 100)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        entries
    }

    async fn verify(&self, org: OrganizationId) -> ai_audit::ChainReport {
        let mut tx = testing::tenant_tx(&self.pool, org).await;
        let report = ai_audit::verify(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
        report
    }

    /// How many requests reached the fake provider carrying `needle`.
    fn requests_with(&self, needle: &str) -> usize {
        self.fake
            .requests()
            .iter()
            .filter(|r| r.content.contains(needle))
            .count()
    }
}

#[tokio::test]
async fn scoring_runs_the_three_steps_and_stores_one_chained_entry() {
    let w = world().await;
    let grant = w.consent(w.candidate, ConsentAction::Granted).await;
    let outcome = w.score(w.candidate).await;
    let ScoreOutcome::Stored(id) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(w.requests_with("Ana Souza"), 1);

    let entries = w.entries().await;
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.id, id);
    assert_eq!(entry.consent_id, grant.id);
    assert_eq!(entry.candidate_id, w.candidate);
    assert_eq!(entry.purpose, Some(Purpose::AiScoring));
    assert_eq!(
        (
            entry.feature.as_str(),
            entry.provider.as_str(),
            entry.model.as_str()
        ),
        (FEATURE, "fake", "fake-model")
    );
    assert_eq!(entry.weights, ai_feature::weights());
    assert_eq!((entry.chain_seq, entry.prev_hash), (1, [0; 32]));
    assert!(entry.has_payload);
    let payloads = testing::snapshot(&w.pool, "ai_audit_payloads").await;
    assert_eq!(payloads.len(), 1);
    assert!(
        payloads[0].contains("Ana Souza"),
        "the payload holds the evaluation"
    );

    let report = w.verify(w.org).await;
    assert!(report.verified, "{report:?}");
    assert_eq!(
        (report.entries, report.head.chain_seq, report.head.row_hash),
        (1, 1, entry.row_hash)
    );

    // A second scoring links to the first.
    w.clock.advance(Duration::from_secs(60));
    assert!(matches!(
        w.score(w.candidate).await,
        ScoreOutcome::Stored(_)
    ));
    let entries = w.entries().await;
    assert_eq!(entries[0].chain_seq, 2);
    assert_eq!(entries[0].prev_hash, entries[1].row_hash);
    assert!(w.verify(w.org).await.verified);
}

#[tokio::test]
async fn without_an_active_consent_nothing_is_sent_and_the_skip_is_recorded() {
    let w = world().await;
    // Never decided.
    assert_eq!(w.score(w.candidate).await, ScoreOutcome::Skipped);
    // Withdrawn.
    w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.candidate, ConsentAction::Withdrawn).await;
    assert_eq!(w.score(w.candidate).await, ScoreOutcome::Skipped);
    // Expired.
    w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.candidate, ConsentAction::Expired).await;
    assert_eq!(w.score(w.candidate).await, ScoreOutcome::Skipped);
    // A grant whose expiry passed on the clock.
    append_consent(
        &w.pool,
        w.org,
        w.unit,
        w.candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        Some(
            start()
                .checked_add(jiff::SignedDuration::from_secs(30))
                .unwrap(),
        ),
        w.clock.now(),
    )
    .await;
    w.clock.advance(Duration::from_secs(31));
    assert_eq!(w.score(w.candidate).await, ScoreOutcome::Skipped);
    // An anonymized candidate, whose grant is still the latest row.
    w.consent(w.other, ConsentAction::Granted).await;
    testing::anonymize_candidate(&w.pool, w.other, w.clock.now()).await;
    assert_eq!(w.score(w.other).await, ScoreOutcome::Skipped);
    // A grant for a notice older than the minimum.
    w.consent(w.candidate, ConsentAction::Granted).await;
    let _raised = raised_min_notice_version(
        &w.pool,
        CountryCode::parse("US").expect("US is a country"),
        Purpose::AiScoring,
        2,
    )
    .await;
    assert_eq!(w.score(w.candidate).await, ScoreOutcome::Skipped);

    assert!(
        w.fake.requests().is_empty(),
        "no gateway call without consent"
    );
    assert!(w.entries().await.is_empty());
    let skips = w.actions(AuditAction::AiSkippedNoConsent).await;
    assert_eq!(skips.len(), 6);
    assert!(
        skips
            .iter()
            .all(|d| *d == json!({ "purpose": "ai_scoring", "feature": FEATURE }))
    );
}

#[tokio::test]
async fn a_proof_is_refused_in_another_transaction() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    let mut first = testing::tenant_tx(&w.pool, w.org).await;
    let proof = require_active_consent(
        &mut first,
        w.unit,
        w.candidate,
        Purpose::AiScoring,
        w.clock.now(),
    )
    .await
    .unwrap();
    let input = ai_inputs::profile(&mut first, &proof).await.unwrap();
    let ticket = proof.ticket();

    let mut second = testing::tenant_tx(&w.pool, w.org).await;
    assert!(matches!(
        ai_inputs::profile(&mut second, &proof).await,
        Err(ConsentError::ProofFromAnotherTransaction)
    ));

    let ctx = AiCallContext {
        organization_id: w.org.as_uuid(),
        purpose: ai_feature::LLM_PURPOSE,
        request_id: String::new(),
    };
    let completion = fake_gateway(w.fake.clone(), w.clock.clone())
        .with_authorization_pool(w.pool.clone())
        .complete_for_candidate::<Value>(
            &ctx,
            &ticket,
            CandidateRequest {
                instructions: "Score.".to_owned(),
                inputs: vec![input],
                image: None,
                schema: ai_feature::schema(),
                max_output_tokens: 100,
            },
            &NoFurtherCheck,
        )
        .await
        .unwrap();
    let weights = ai_feature::weights();
    let entry = || NewAiAuditEntry {
        completion: &completion,
        feature: FEATURE,
        prompt_version: ai_feature::PROMPT_VERSION,
        weights: &weights,
        outcome: &completion.value,
    };
    assert!(matches!(
        ai_audit::append(&mut second, &proof, entry(), w.clock.now()).await,
        Err(AppendError::ProofFromAnotherTransaction)
    ));
    second.commit().await.unwrap();

    // In its own transaction, the same proof is accepted.
    ai_audit::append(&mut first, &proof, entry(), w.clock.now())
        .await
        .unwrap();
    first.commit().await.unwrap();
    assert_eq!(w.entries().await.len(), 1);
}

#[tokio::test]
async fn a_ticket_of_another_organization_or_candidate_is_refused_before_any_call() {
    let w = world().await;
    let (globex, _, _, _) = organization(&w.pool, "globex").await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.other, ConsentAction::Granted).await;
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let proof = require_active_consent(
        &mut tx,
        w.unit,
        w.candidate,
        Purpose::AiScoring,
        w.clock.now(),
    )
    .await
    .unwrap();
    let own = ai_inputs::profile(&mut tx, &proof).await.unwrap();
    let other_proof =
        require_active_consent(&mut tx, w.unit, w.other, Purpose::AiScoring, w.clock.now())
            .await
            .unwrap();
    let foreign = ai_inputs::profile(&mut tx, &other_proof).await.unwrap();
    let ticket = proof.ticket();
    tx.commit().await.unwrap();

    let gateway =
        fake_gateway(w.fake.clone(), w.clock.clone()).with_authorization_pool(w.pool.clone());
    let request = |inputs| CandidateRequest {
        instructions: "Score.".to_owned(),
        inputs,
        image: None,
        schema: ai_feature::schema(),
        max_output_tokens: 100,
    };
    let ctx = |org: OrganizationId| AiCallContext {
        organization_id: org.as_uuid(),
        purpose: ai_feature::LLM_PURPOSE,
        request_id: String::new(),
    };
    // An input of another candidate under this candidate's ticket.
    let refused = gateway
        .complete_for_candidate::<Value>(
            &ctx(w.org),
            &ticket,
            request(vec![own.clone(), foreign]),
            &NoFurtherCheck,
        )
        .await;
    assert!(
        matches!(refused, Err(CandidateCallError::TicketMismatch)),
        "{refused:?}"
    );
    // The ticket in a call of another organization.
    let refused = gateway
        .complete_for_candidate::<Value>(
            &ctx(globex),
            &ticket,
            request(vec![own.clone()]),
            &NoFurtherCheck,
        )
        .await;
    assert!(
        matches!(refused, Err(CandidateCallError::TicketMismatch)),
        "{refused:?}"
    );
    assert!(w.fake.requests().is_empty(), "nothing was sent");

    gateway
        .complete_for_candidate::<Value>(&ctx(w.org), &ticket, request(vec![own]), &NoFurtherCheck)
        .await
        .expect("its own call");
    assert_eq!(w.fake.requests().len(), 1);
}

#[tokio::test]
async fn the_insert_trigger_refuses_a_consent_that_is_not_the_latest_grant() {
    let w = world().await;
    let first = w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.candidate, ConsentAction::Withdrawn).await;
    let withdrawn = try_insert_ai_audit_row(&w.pool, w.org, w.unit, w.candidate, first.id)
        .await
        .unwrap_err();
    assert!(
        withdrawn.starts_with("23514") && withdrawn.contains("latest granted"),
        "{withdrawn}"
    );

    let second = w.consent(w.candidate, ConsentAction::Granted).await;
    let superseded = try_insert_ai_audit_row(&w.pool, w.org, w.unit, w.candidate, first.id)
        .await
        .unwrap_err();
    assert!(superseded.starts_with("23514"), "{superseded}");

    // A grant of another candidate is refused too (by the trigger, before the foreign key).
    let others = w.consent(w.other, ConsentAction::Granted).await;
    let crossed = try_insert_ai_audit_row(&w.pool, w.org, w.unit, w.candidate, others.id)
        .await
        .unwrap_err();
    assert!(
        crossed.starts_with("23514") || crossed.starts_with("23503"),
        "{crossed}"
    );

    // The latest grant passes the trigger.
    try_insert_ai_audit_row(&w.pool, w.org, w.unit, w.candidate, second.id)
        .await
        .expect("the latest grant");
}

/// Runs a scoring whose call stops on the fake's gate, runs `during` while it is in flight,
/// then releases the call. Returns the outcome and what `during` returned.
async fn with_call_in_flight<T, F, Fut>(w: &World, during: F) -> (ScoreOutcome, T)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    w.fake.script(FakeStep::Gated {
        output: json!({ "score": 70, "citations": ["Name: Ana Souza"] }).to_string(),
        started: started.clone(),
        release: release.clone(),
    });
    let feature = w.feature.clone();
    let (org, unit, candidate) = (w.org, w.unit, w.candidate);
    let task =
        tokio::spawn(async move { feature.score(org, unit, candidate, Actor::System).await });
    tokio::time::timeout(BOUND, started.notified())
        .await
        .expect("the call started");
    let value = during().await;
    release.notify_one();
    let outcome = tokio::time::timeout(BOUND, task)
        .await
        .expect("the scoring ended")
        .unwrap()
        .expect("score");
    (outcome, value)
}

#[tokio::test]
async fn a_withdrawal_during_the_call_discards_the_result() {
    let w = world().await;
    let grant = w.consent(w.candidate, ConsentAction::Granted).await;
    let (outcome, withdrawal) =
        with_call_in_flight(&w, || w.consent(w.candidate, ConsentAction::Withdrawn)).await;
    assert_eq!(outcome, ScoreOutcome::Discarded);
    assert_eq!(
        w.requests_with("Ana Souza"),
        1,
        "the call began under an active consent"
    );
    assert!(w.entries().await.is_empty());
    assert!(
        testing::snapshot(&w.pool, "ai_audit_payloads")
            .await
            .is_empty()
    );
    let discarded = w.actions(AuditAction::AiDiscardedConsentChanged).await;
    assert_eq!(
        discarded,
        [json!({
            "purpose": "ai_scoring",
            "feature": FEATURE,
            "consent_id": grant.id,
            "latest_consent_id": withdrawal.id,
        })]
    );
}

#[tokio::test]
async fn a_withdrawal_and_a_new_grant_during_the_call_discard_the_result() {
    let w = world().await;
    let grant = w.consent(w.candidate, ConsentAction::Granted).await;
    let (outcome, regrant) = with_call_in_flight(&w, || async {
        w.consent(w.candidate, ConsentAction::Withdrawn).await;
        w.consent(w.candidate, ConsentAction::Granted).await
    })
    .await;
    assert_eq!(outcome, ScoreOutcome::Discarded);
    assert!(w.entries().await.is_empty());
    let discarded = w.actions(AuditAction::AiDiscardedConsentChanged).await;
    assert_eq!(discarded.len(), 1);
    assert_eq!(discarded[0]["consent_id"], json!(grant.id));
    assert_eq!(discarded[0]["latest_consent_id"], json!(regrant.id));

    // The new grant covers the next scoring.
    assert!(matches!(
        w.score(w.candidate).await,
        ScoreOutcome::Stored(_)
    ));
}

#[tokio::test]
async fn a_withdrawal_waits_for_a_commit_that_holds_the_candidate_lock() {
    let w = world().await;
    let grant = w.consent(w.candidate, ConsentAction::Granted).await;
    // A commit transaction that holds its proof: the candidate row is locked FOR SHARE.
    let mut commit = testing::tenant_tx(&w.pool, w.org).await;
    let proof = require_active_consent(
        &mut commit,
        w.unit,
        w.candidate,
        Purpose::AiScoring,
        w.clock.now(),
    )
    .await
    .unwrap();
    assert_eq!(proof.consent_id(), grant.id);
    let pid = testing::backend_pid(&mut commit).await;
    let (pool, org, unit, candidate, now) =
        (w.pool.clone(), w.org, w.unit, w.candidate, w.clock.now());
    let withdrawal = tokio::spawn(async move {
        append_consent(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            ConsentAction::Withdrawn,
            1,
            None,
            now,
        )
        .await
    });
    tokio::time::timeout(BOUND, testing::until_someone_waits_on(&w.pool, pid))
        .await
        .expect("the withdrawal waits");
    // While the lock is held, the grant is still the latest row.
    let mut probe = testing::tenant_tx(&w.pool, w.org).await;
    let latest =
        repo::privacy_consents::latest(&mut probe, w.unit, w.candidate, Purpose::AiScoring)
            .await
            .unwrap()
            .unwrap();
    probe.commit().await.unwrap();
    assert_eq!(latest.id, grant.id);
    commit.commit().await.unwrap();
    let withdrawn = tokio::time::timeout(BOUND, withdrawal)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(withdrawn.action, ConsentAction::Withdrawn);
}

#[tokio::test]
async fn concurrent_appends_keep_one_chain_and_organizations_do_not_wait_for_each_other() {
    let w = world().await;
    let (globex, globex_unit, globex_candidate, _) = organization(&w.pool, "globex").await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.other, ConsentAction::Granted).await;
    append_consent(
        &w.pool,
        globex,
        globex_unit,
        globex_candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        w.clock.now(),
    )
    .await;

    // Eight scorings of two candidates of one organization at once.
    let mut tasks = Vec::new();
    for n in 0..8 {
        let feature = w.feature.clone();
        let (org, unit) = (w.org, w.unit);
        let candidate = if n % 2 == 0 { w.candidate } else { w.other };
        tasks.push(tokio::spawn(async move {
            feature.score(org, unit, candidate, Actor::System).await
        }));
    }
    for task in tasks {
        assert!(matches!(
            task.await.unwrap().unwrap(),
            ScoreOutcome::Stored(_)
        ));
    }
    let report = w.verify(w.org).await;
    assert!(report.verified, "{report:?}");
    assert_eq!((report.entries, report.head.chain_seq), (8, 8));
    let mut seqs: Vec<i64> = w.entries().await.iter().map(|e| e.chain_seq).collect();
    seqs.sort_unstable();
    assert_eq!(seqs, (1..=8).collect::<Vec<_>>());

    // Hold acme's head locked, as an append in flight does.
    let mut held = testing::tenant_tx(&w.pool, w.org).await;
    repo::ai_audit::lock_head(&mut held).await.unwrap();
    let pid = testing::backend_pid(&mut held).await;

    // Globex appends while acme's head is held: it never waits for acme.
    let globex_scoring = w
        .feature
        .score(globex, globex_unit, globex_candidate, Actor::System);
    let outcome = tokio::time::timeout(BOUND, globex_scoring)
        .await
        .expect("globex does not wait")
        .unwrap();
    assert!(matches!(outcome, ScoreOutcome::Stored(_)));

    // Another acme append waits for the held head, then links after it.
    let feature = w.feature.clone();
    let (org, unit, candidate) = (w.org, w.unit, w.candidate);
    let queued =
        tokio::spawn(async move { feature.score(org, unit, candidate, Actor::System).await });
    tokio::time::timeout(BOUND, testing::until_someone_waits_on(&w.pool, pid))
        .await
        .expect("acme waits for its head");
    held.commit().await.unwrap();
    assert!(matches!(
        tokio::time::timeout(BOUND, queued)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        ScoreOutcome::Stored(_)
    ));
    let report = w.verify(w.org).await;
    assert!(report.verified && report.entries == 9, "{report:?}");
    let report = w.verify(globex).await;
    assert!(report.verified && report.entries == 1, "{report:?}");
}

/// An append of `candidate` that has inserted its row and moved the head, not yet committed.
async fn append_in_flight(w: &World, candidate: CandidateId) -> TenantTx {
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let proof = require_active_consent(
        &mut tx,
        w.unit,
        candidate,
        Purpose::AiScoring,
        w.clock.now(),
    )
    .await
    .unwrap();
    let input = ai_inputs::profile(&mut tx, &proof).await.unwrap();
    let ctx = AiCallContext {
        organization_id: w.org.as_uuid(),
        purpose: ai_feature::LLM_PURPOSE,
        request_id: String::new(),
    };
    let completion = fake_gateway(w.fake.clone(), w.clock.clone())
        .with_authorization_pool(w.pool.clone())
        .complete_for_candidate::<Value>(
            &ctx,
            &proof.ticket(),
            CandidateRequest {
                instructions: "Score.".to_owned(),
                inputs: vec![input],
                image: None,
                schema: ai_feature::schema(),
                max_output_tokens: 100,
            },
            &NoFurtherCheck,
        )
        .await
        .unwrap();
    let weights = ai_feature::weights();
    let entry = NewAiAuditEntry {
        completion: &completion,
        feature: FEATURE,
        prompt_version: ai_feature::PROMPT_VERSION,
        weights: &weights,
        outcome: &completion.value,
    };
    ai_audit::append(&mut tx, &proof, entry, w.clock.now())
        .await
        .unwrap();
    tx
}

/// Verifies and records the outcome; the append in flight commits after verification read the
/// rows and before it finishes.
async fn verify_while_committing(w: &World, append: TenantTx) -> ai_audit::ChainReport {
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let report = ai_audit::verify_and_record_pausing(
        &mut tx,
        Actor::System,
        None,
        w.clock.now(),
        async move { append.commit().await.unwrap() },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    report
}

#[tokio::test]
async fn an_append_committed_during_verification_is_not_a_broken_chain() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    assert!(matches!(
        w.score(w.candidate).await,
        ScoreOutcome::Stored(_)
    ));
    let append = append_in_flight(&w, w.candidate).await;

    let report = verify_while_committing(&w, append).await;
    assert!(report.verified, "{report:?}");
    assert_eq!((report.entries, report.head.chain_seq), (1, 1));
    let recorded = w.actions(AuditAction::AiAuditChainVerified).await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["verified"], json!(true), "{}", recorded[0]);
    assert_eq!(recorded[0]["head_chain_seq"], json!(1), "{}", recorded[0]);

    // The committed append is checked by the next run.
    let report = w.verify(w.org).await;
    assert!(report.verified && report.entries == 2, "{report:?}");
}

#[tokio::test]
async fn the_first_append_committed_during_verification_is_not_a_broken_chain() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    // The organization has no head yet: the append in flight creates it.
    let append = append_in_flight(&w, w.candidate).await;

    let report = verify_while_committing(&w, append).await;
    assert!(report.verified, "{report:?}");
    assert_eq!((report.entries, report.head.chain_seq), (0, 0));
    let recorded = w.actions(AuditAction::AiAuditChainVerified).await;
    assert_eq!(recorded[0]["verified"], json!(true), "{}", recorded[0]);

    let report = w.verify(w.org).await;
    assert!(report.verified && report.entries == 1, "{report:?}");
}

#[tokio::test]
async fn a_head_moved_back_behind_committed_rows_is_a_broken_chain() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    for _ in 0..2 {
        assert!(matches!(
            w.score(w.candidate).await,
            ScoreOutcome::Stored(_)
        ));
    }
    ai_feature::tamper_with_ai_audit_log(
        &w.pool,
        &format!(
            "UPDATE ai_audit_chain_heads h SET chain_seq = 1, row_hash = l.row_hash \
             FROM ai_scoring_audit_logs l \
             WHERE h.organization_id = '{0}' AND l.organization_id = '{0}' AND l.chain_seq = 1",
            w.org
        ),
    )
    .await;
    let report = w.verify(w.org).await;
    assert!(!report.verified, "{report:?}");
    assert_eq!(
        report.broken_reason,
        Some(ai_audit::BrokenReason::HeadMismatch)
    );
    assert_eq!(report.head.chain_seq, 1);

    // The head removed while rows remain.
    ai_feature::tamper_with_ai_audit_log(
        &w.pool,
        &format!(
            "DELETE FROM ai_audit_chain_heads WHERE organization_id = '{}'",
            w.org
        ),
    )
    .await;
    let report = w.verify(w.org).await;
    assert!(!report.verified, "{report:?}");
    assert_eq!(
        report.broken_reason,
        Some(ai_audit::BrokenReason::HeadMismatch)
    );
}

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn vector_row(r: &Value) -> ChainRow {
    let uuid = |key: &str| uuid::Uuid::parse_str(r[key].as_str().unwrap()).unwrap();
    let text = |key: &str| r[key].as_str().unwrap().to_owned();
    let bytes = |key: &str| -> [u8; 32] {
        hex::decode(r[key].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap()
    };
    let occurred_at: Timestamp = text("occurred_at").parse().unwrap();
    assert_eq!(
        occurred_at.as_microsecond(),
        r["occurred_at_micros"].as_i64().unwrap()
    );
    ChainRow {
        id: uuid("id"),
        organization_id: uuid("organization_id"),
        business_unit_id: uuid("business_unit_id"),
        candidate_id: uuid("candidate_id"),
        purpose: text("purpose"),
        consent_id: uuid("consent_id"),
        feature: text("feature"),
        llm_purpose: text("llm_purpose"),
        provider: text("provider"),
        model: text("model"),
        prompt_version: text("prompt_version"),
        weights: text("weights"),
        input_digest: bytes("input_digest_hex"),
        payload_digest: bytes("payload_digest_hex"),
        usage_record_id: r["usage_record_id"]
            .as_str()
            .map(|id| uuid::Uuid::parse_str(id).unwrap()),
        request_id: text("request_id"),
        occurred_at_micros: occurred_at.as_microsecond(),
        chain_version: i32::try_from(r["chain_version"].as_i64().unwrap()).unwrap(),
        chain_seq: r["chain_seq"].as_i64().unwrap(),
        prev_hash: bytes("prev_hash_hex"),
        row_hash: [0; 32],
    }
}

fn assert_vector(vector: &Value) {
    let row = vector_row(&vector["row"]);
    assert_eq!(
        hex::encode(row.encode().unwrap()),
        vector["encoding_hex"].as_str().unwrap()
    );
    assert_eq!(
        hex::encode(row.compute_hash().unwrap()),
        vector["row_hash_hex"].as_str().unwrap()
    );
}

#[test]
fn the_encoding_of_a_fixed_row_matches_the_committed_vector() {
    let v1 = fixture("ai-audit-chain-v1.json");
    assert_vector(&v1);
    for v2 in fixture("ai-audit-chain-v2.json")["vectors"]
        .as_array()
        .unwrap()
    {
        assert_vector(v2);
    }
    // Version 1 has no way to say that there is no usage record.
    let mut row = vector_row(&v1["row"]);
    row.usage_record_id = None;
    assert_eq!(row.encode(), None);
}

const BEFORE_V2: i64 = 20261231000200;

/// The rows version 1 wrote, as stored, without the columns a later migration may add.
async fn scoped(pool: &PgPool, org: OrganizationId) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn stored_rows(pool: &PgPool, org: OrganizationId) -> Value {
    let mut tx = scoped(pool, org).await;
    let rows: Value = sqlx::query_scalar(
        "SELECT jsonb_agg(to_jsonb(l) ORDER BY l.chain_seq) FROM ai_scoring_audit_logs l
         WHERE l.chain_version = 1",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    rows
}

/// Appends a row as the version 1 writer does.
async fn append_v1(w: &World, consent: ConsentId) {
    ai_feature::append_version_1_row(&w.pool, w.org, w.unit, w.candidate, consent, w.clock.now())
        .await;
}

/// Records a score computed from stored embeddings.
async fn append_stored_score(w: &World) -> AiAuditEntryId {
    let weights = Weights {
        talent_search: None,
        criteria: vec![WeightedCriterion {
            criterion_id: Some(uuid::Uuid::from_u128(1)),
            name: String::new(),
            weight: 100,
        }],
        components: Some(ScoreComponents {
            overall_skill: 40,
            recent_skill: 40,
            seniority: 20,
            recency_window_months: 36,
            seniority_min_years: None,
        }),
    };
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let proof = require_active_consent(
        &mut tx,
        w.unit,
        w.candidate,
        Purpose::AiScoring,
        w.clock.now(),
    )
    .await
    .unwrap();
    let outcome = json!({ "score_100": 80 });
    let id = ai_audit::append_score(
        &mut tx,
        &proof,
        NewScoreEntry {
            embeddings: ScoreEmbeddings::Stored {
                provider: ProviderKind::Fake,
                model: "fake-embed",
                inputs: &[("criteria", "digests")],
                request_id: "",
            },
            prompt_version: "1",
            weights: &weights,
            resume_parse_id: PARSE_ID,
            outcome: &outcome,
        },
        w.clock.now(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn a_stored_score_keeps_its_resume_parse_in_a_payload_the_chain_covers() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    let id = append_stored_score(&w).await;

    let mut tx = scoped(&w.pool, w.org).await;
    let parse: Option<String> = sqlx::query_scalar(
        "SELECT outcome::jsonb ->> 'resume_parse_id' FROM ai_audit_payloads WHERE entry_id = $1",
    )
    .bind(id.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    drop(tx);
    assert_eq!(parse, Some(PARSE_ID.to_string()));
    assert!(w.verify(w.org).await.verified);

    ai_feature::tamper_with_ai_audit_log(
        &w.pool,
        &format!(
            "UPDATE ai_audit_payloads SET outcome = replace(outcome, '{PARSE_ID}', \
             '{}') WHERE entry_id = '{}'",
            uuid::Uuid::nil(),
            id.as_uuid()
        ),
    )
    .await;
    let report = w.verify(w.org).await;
    assert_eq!(
        report.broken_reason,
        Some(ai_audit::BrokenReason::PayloadMismatch),
        "{report:?}"
    );
}

#[tokio::test]
async fn a_score_outcome_that_cannot_hold_the_resume_parse_is_refused() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    for outcome in [
        json!([80]),
        json!("80"),
        json!(null),
        json!({ "resume_parse_id": PARSE_ID }),
    ] {
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        let proof = require_active_consent(
            &mut tx,
            w.unit,
            w.candidate,
            Purpose::AiScoring,
            w.clock.now(),
        )
        .await
        .unwrap();
        let result = ai_audit::append_score(
            &mut tx,
            &proof,
            NewScoreEntry {
                embeddings: ScoreEmbeddings::Stored {
                    provider: ProviderKind::Fake,
                    model: "fake-embed",
                    inputs: &[("criteria", "digests")],
                    request_id: "",
                },
                prompt_version: "1",
                weights: &Weights::default(),
                resume_parse_id: PARSE_ID,
                outcome: &outcome,
            },
            w.clock.now(),
        )
        .await;
        assert!(
            matches!(result, Err(ai_audit::AppendError::UnusableScoreOutcome)),
            "{outcome}: {result:?}"
        );
    }
    assert!(w.entries().await.is_empty());
}

/// A criterion's name is recruiter text, which a score never puts on the chain (spec §4).
#[tokio::test]
async fn a_score_whose_weights_name_a_criterion_is_refused() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    let weights = Weights {
        criteria: vec![ai_audit::WeightedCriterion {
            criterion_id: Some(PARSE_ID),
            name: "Ten years of Rust".to_owned(),
            weight: 5,
        }],
        components: None,
        talent_search: None,
    };
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let proof = require_active_consent(
        &mut tx,
        w.unit,
        w.candidate,
        Purpose::AiScoring,
        w.clock.now(),
    )
    .await
    .unwrap();
    let result = ai_audit::append_score(
        &mut tx,
        &proof,
        NewScoreEntry {
            embeddings: ScoreEmbeddings::Stored {
                provider: ProviderKind::Fake,
                model: "fake-embed",
                inputs: &[("criteria", "digests")],
                request_id: "",
            },
            prompt_version: "1",
            weights: &weights,
            resume_parse_id: PARSE_ID,
            outcome: &json!({ "score_100": 80 }),
        },
        w.clock.now(),
    )
    .await;
    assert!(
        matches!(result, Err(ai_audit::AppendError::NamedScoreCriterion)),
        "{result:?}"
    );
    tx.commit().await.unwrap();
    assert!(w.entries().await.is_empty());
}

#[tokio::test]
async fn rows_of_version_1_keep_their_bytes_and_verify_in_a_mixed_chain() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    Migrator {
        migrations: db::MIGRATOR
            .iter()
            .filter(|migration| migration.version < BEFORE_V2)
            .cloned()
            .collect(),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .expect("the schema before version 2");
    // A consent change enqueues its jobs, so the queue tables must exist.
    underway::run_migrations(&pool).await.expect("the queue");
    let w = world_on(test_db, pool).await;
    let grant = w.consent(w.candidate, ConsentAction::Granted).await;
    append_v1(&w, grant.id).await;
    append_v1(&w, grant.id).await;
    let before = stored_rows(&w.pool, w.org).await;

    db::migrate(&w.pool).await.expect("migrate");
    let score = append_stored_score(&w).await;

    assert_eq!(stored_rows(&w.pool, w.org).await, before);
    let report = w.verify(w.org).await;
    assert!(report.verified, "{report:?}");
    assert_eq!(report.entries, 3);
    let entry = &w.entries().await[0];
    assert_eq!(entry.id, score);
    assert_eq!(
        (entry.chain_version, entry.usage_record_id),
        (2, None),
        "a score from stored embeddings"
    );
    assert_eq!(
        (
            entry.feature.as_str(),
            entry.provider.as_str(),
            entry.model.as_str()
        ),
        ("fit.score", "fake", "fake-embed")
    );
    assert_eq!(entry.weights.components.unwrap().recency_window_months, 36);
}

#[tokio::test]
async fn only_a_version_2_score_may_lack_a_usage_record() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    append_stored_score(&w).await;
    for (change, seq) in [("feature = 'resume.parse'", 2), ("chain_version = 1", 3)] {
        let mut tx = scoped(&w.pool, w.org).await;
        let columns: String = sqlx::query_scalar(
            "SELECT string_agg(column_name, ', ' ORDER BY ordinal_position)
             FROM information_schema.columns
             WHERE table_schema = current_schema() AND table_name = 'ai_scoring_audit_logs'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let copy = format!(
            "CREATE TEMP TABLE copy ON COMMIT DROP AS SELECT * FROM ai_scoring_audit_logs LIMIT 1;
             UPDATE copy SET id = gen_random_uuid(), chain_seq = {seq}, {change};
             INSERT INTO ai_scoring_audit_logs ({columns}) SELECT {columns} FROM copy"
        );
        let error = sqlx::raw_sql(&copy).execute(&mut *tx).await.unwrap_err();
        assert!(
            error.to_string().contains("usage_record_check"),
            "{change}: {error}"
        );
    }
}

/// The accepted row differs from the refused one in its version alone.
#[tokio::test]
async fn a_talent_search_row_may_lack_a_usage_record_only_in_version_2() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    append_stored_score(&w).await;
    for (version, accepted) in [(2, true), (1, false)] {
        let mut tx = scoped(&w.pool, w.org).await;
        let columns: String = sqlx::query_scalar(
            "SELECT string_agg(column_name, ', ' ORDER BY ordinal_position)
             FROM information_schema.columns
             WHERE table_schema = current_schema() AND table_name = 'ai_scoring_audit_logs'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let copy = format!(
            "CREATE TEMP TABLE copy ON COMMIT DROP AS SELECT * FROM ai_scoring_audit_logs LIMIT 1;
             UPDATE copy SET id = gen_random_uuid(), chain_seq = 2, feature = 'talent.search',
                 usage_record_id = NULL, chain_version = {version};
             INSERT INTO ai_scoring_audit_logs ({columns}) SELECT {columns} FROM copy"
        );
        let inserted = sqlx::raw_sql(&copy).execute(&mut *tx).await;
        match inserted {
            Ok(_) => assert!(accepted, "version {version} was accepted"),
            Err(error) => assert!(
                !accepted && error.to_string().contains("usage_record_check"),
                "version {version}: {error}"
            ),
        }
    }
}

#[tokio::test]
async fn the_input_digest_compares_inputs_only_while_the_salt_exists() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    let ScoreOutcome::Stored(id) = w.score(w.candidate).await else {
        panic!("stored")
    };
    let original = "Name: Ana Souza\nCountry of residence: unknown";
    let compare = |id: AiAuditEntryId, text: &'static str| {
        let pool = w.pool.clone();
        let org = w.org;
        async move {
            let mut tx = testing::tenant_tx(&pool, org).await;
            let result = ai_audit::compare_inputs(&mut tx, id, &[("profile", text)])
                .await
                .unwrap();
            tx.commit().await.unwrap();
            result
        }
    };
    assert_eq!(compare(id, original).await, Some(InputComparison::Matches));
    assert_eq!(
        compare(id, "Name: Ana Souza\nCountry of residence: BR").await,
        Some(InputComparison::DoesNotMatch)
    );
    assert_eq!(compare(AiAuditEntryId::new(), original).await, None);
    // Verification cannot tell which inputs were sent: it passes whatever is claimed.
    assert!(w.verify(w.org).await.verified);

    // Erasure: the payload goes with the anonymization; the row still verifies and counts as
    // erased, and nothing can be compared any more.
    testing::anonymize_candidate(&w.pool, w.candidate, w.clock.now()).await;
    ai_feature::tamper_with_ai_audit_log(
        &w.pool,
        &format!("DELETE FROM ai_audit_payloads WHERE entry_id = '{id}'"),
    )
    .await;
    assert_eq!(
        compare(id, original).await,
        Some(InputComparison::SaltErased)
    );
    let report = w.verify(w.org).await;
    assert!(report.verified, "{report:?}");
    assert_eq!(report.erased_entries, 1);
}

/// REL-01 through the repository API, with row-level security open: only the queries' own
/// filters keep other organizations, units, and candidates out.
#[tokio::test]
async fn ai_audit_queries_filter_on_the_organization_the_unit_and_the_candidate() {
    let w = world().await;
    let (globex, globex_unit, globex_candidate, _) = organization(&w.pool, "globex").await;
    let second_unit = testing::create_business_unit(&w.pool, w.org, "Acme Two").await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    append_consent(
        &w.pool,
        globex,
        globex_unit,
        globex_candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        w.clock.now(),
    )
    .await;
    let ScoreOutcome::Stored(own) = w.score(w.candidate).await else {
        panic!()
    };
    let ScoreOutcome::Stored(foreign) = w
        .feature
        .score(globex, globex_unit, globex_candidate, Actor::System)
        .await
        .unwrap()
    else {
        panic!()
    };
    // Globex's chain runs past acme's.
    assert!(matches!(
        w.feature
            .score(globex, globex_unit, globex_candidate, Actor::System)
            .await
            .unwrap(),
        ScoreOutcome::Stored(_)
    ));

    let mut tx = testing::tenant_tx_without_row_level_security(&w.pool, w.org).await;
    // The candidate lock sees only the unit's own candidate.
    assert!(
        repo::ai_audit::lock_candidate(&mut tx, w.unit, w.candidate)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        repo::ai_audit::lock_candidate(&mut tx, second_unit, w.candidate)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::ai_audit::lock_candidate(&mut tx, globex_unit, globex_candidate)
            .await
            .unwrap()
            .is_none()
    );
    // The head, the chain, the list, a candidate's entries, and the digest: acme's only.
    let head = repo::ai_audit::head(&mut tx).await.unwrap().unwrap();
    assert_eq!(head.chain_seq, 1);
    assert_eq!(repo::ai_audit::lock_head(&mut tx).await.unwrap(), head);
    let chain = repo::ai_audit::chain_batch(&mut tx, 0, i64::MAX, 100)
        .await
        .unwrap();
    assert_eq!(
        chain.iter().map(|(row, _)| row.id).collect::<Vec<_>>(),
        [own.as_uuid()]
    );
    // Globex's second row is not acme's.
    assert_eq!(
        repo::ai_audit::first_seq_after(&mut tx, 0).await.unwrap(),
        Some(1)
    );
    assert_eq!(
        repo::ai_audit::first_seq_after(&mut tx, 1).await.unwrap(),
        None
    );
    let listed = repo::ai_audit::list(&mut tx, None, None, None, 100)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert!(
        repo::ai_audit::list(
            &mut tx,
            Some(globex_unit),
            Some(globex_candidate),
            None,
            100
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        repo::ai_audit::for_candidate(&mut tx, globex_unit, globex_candidate, None, 100)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        repo::ai_audit::for_candidate(&mut tx, second_unit, w.candidate, None, 100)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        repo::ai_audit::for_candidate(&mut tx, w.unit, w.candidate, None, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    // A later page, after a key.
    assert!(
        repo::ai_audit::for_candidate(
            &mut tx,
            globex_unit,
            globex_candidate,
            Some((0, uuid::Uuid::nil())),
            100
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(
        repo::ai_audit::digest_and_salt(&mut tx, foreign)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        repo::ai_audit::digest_and_salt(&mut tx, own)
            .await
            .unwrap()
            .is_some()
    );
    tx.commit().await.unwrap();

    // Each organization's chain verifies on its own.
    assert!(w.verify(w.org).await.verified);
    assert!(w.verify(globex).await.verified);

    let ran = testing::recorded_queries();
    for query in repo::ai_audit::QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}

/// Row-level security alone keeps another organization's rows out of the three tables.
#[tokio::test]
async fn row_level_security_hides_other_organizations_ai_audit_rows() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    assert!(matches!(
        w.score(w.candidate).await,
        ScoreOutcome::Stored(_)
    ));
    let (globex, _, _, _) = organization(&w.pool, "globex").await;
    let mut tx = testing::tenant_tx(&w.pool, globex).await;
    for table in [
        "ai_scoring_audit_logs",
        "ai_audit_payloads",
        "ai_audit_chain_heads",
    ] {
        assert_eq!(testing::count_rows(&mut tx, table).await, 0, "{table}");
    }
    tx.commit().await.unwrap();
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    for table in [
        "ai_scoring_audit_logs",
        "ai_audit_payloads",
        "ai_audit_chain_heads",
    ] {
        assert_eq!(testing::count_rows(&mut tx, table).await, 1, "{table}");
    }
    tx.commit().await.unwrap();
}

fn search_weights() -> Weights {
    Weights {
        talent_search: Some(TalentSearchWeights {
            kind: Some(TalentSearchKind::Structured),
            rrf_k: Some(60),
            filter: None,
        }),
        ..Weights::default()
    }
}

fn ranked<'a>(weights: &'a Weights, outcome: &'a Value) -> ComputedEntry<'a> {
    ComputedEntry {
        feature: "talent.search",
        llm_purpose: "talent.rank",
        embedding: None,
        prompt_version: "talent-v1",
        weights,
        inputs: &[("semantic_text", "rust engineer")],
        outcome,
    }
}

#[tokio::test]
async fn a_page_of_computed_entries_links_one_row_per_candidate_in_order() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.other, ConsentAction::Granted).await;
    let weights = search_weights();
    let (first, second) = (json!({ "rank": 1 }), json!({ "rank": 2 }));

    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let mut proofs = Vec::new();
    for candidate in [w.candidate, w.other] {
        proofs.push(
            require_active_consent(
                &mut tx,
                w.unit,
                candidate,
                Purpose::AiScoring,
                w.clock.now(),
            )
            .await
            .expect("consent"),
        );
    }
    let mut by_model = ranked(&weights, &second);
    by_model.embedding = Some((ProviderKind::OpenAiCompatible, "embedding-model"));
    let ids = ai_audit::append_computed_many(
        &mut tx,
        &[
            (&proofs[0], ranked(&weights, &first)),
            (&proofs[1], by_model),
        ],
        w.clock.now(),
    )
    .await
    .expect("append");
    let one =
        ai_audit::append_computed(&mut tx, &proofs[0], ranked(&weights, &first), w.clock.now())
            .await
            .expect("append one");
    tx.commit().await.unwrap();

    let mut entries = w.entries().await;
    entries.sort_by_key(|entry| entry.chain_seq);
    assert_eq!(
        entries.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![ids[0], ids[1], one]
    );
    assert_eq!(
        entries.iter().map(|e| e.candidate_id).collect::<Vec<_>>(),
        vec![w.candidate, w.other, w.candidate]
    );
    for entry in &entries {
        assert_eq!(entry.weights, weights);
        assert_eq!(entry.usage_record_id, None);
    }
    assert_eq!(
        (entries[0].provider.as_str(), entries[0].model.as_str()),
        ("veytor", "full-text")
    );
    assert_eq!(entries[1].model, "embedding-model");
    // Nothing chained is shared by two entries that could name one search.
    assert_ne!(entries[0].request_id, entries[1].request_id);
    assert_ne!(entries[0].input_digest, entries[2].input_digest);
    assert!(w.verify(w.org).await.verified);
}

#[tokio::test]
async fn one_proof_from_another_transaction_refuses_the_whole_page() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.other, ConsentAction::Granted).await;
    let weights = search_weights();
    let outcome = json!({ "rank": 1 });

    let mut earlier = testing::tenant_tx(&w.pool, w.org).await;
    let stale = require_active_consent(
        &mut earlier,
        w.unit,
        w.other,
        Purpose::AiScoring,
        w.clock.now(),
    )
    .await
    .expect("consent");
    earlier.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let fresh = require_active_consent(
        &mut tx,
        w.unit,
        w.candidate,
        Purpose::AiScoring,
        w.clock.now(),
    )
    .await
    .expect("consent");
    let refused = ai_audit::append_computed_many(
        &mut tx,
        &[
            (&fresh, ranked(&weights, &outcome)),
            (&stale, ranked(&weights, &outcome)),
        ],
        w.clock.now(),
    )
    .await;
    assert!(matches!(
        refused,
        Err(AppendError::ProofFromAnotherTransaction)
    ));
    tx.commit().await.unwrap();
    assert!(w.entries().await.is_empty());
}

/// A proof of the candidate's active consent for `purpose`, in `tx`.
async fn proof_of(
    w: &World,
    tx: &mut TenantTx,
    candidate: CandidateId,
    purpose: Purpose,
) -> ConsentProof {
    require_active_consent(tx, w.unit, candidate, purpose, w.clock.now())
        .await
        .expect("consent")
}

async fn head(w: &World) -> Option<(i64, [u8; 32])> {
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let head = repo::ai_audit::head(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    head.map(|head| (head.chain_seq, head.row_hash))
}

#[tokio::test]
async fn a_proof_of_another_purpose_refuses_the_whole_page() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    append_consent(
        &w.pool,
        w.org,
        w.unit,
        w.other,
        Purpose::InterviewRecording,
        ConsentAction::Granted,
        1,
        None,
        w.clock.now(),
    )
    .await;
    let weights = search_weights();
    let outcome = json!({ "rank": 1 });

    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let scoring = proof_of(&w, &mut tx, w.candidate, Purpose::AiScoring).await;
    let recording = proof_of(&w, &mut tx, w.other, Purpose::InterviewRecording).await;
    let refused = ai_audit::append_computed_many(
        &mut tx,
        &[
            (&scoring, ranked(&weights, &outcome)),
            (&recording, ranked(&weights, &outcome)),
        ],
        w.clock.now(),
    )
    .await;
    assert!(matches!(refused, Err(AppendError::NotThisConsent)));
    tx.commit().await.unwrap();

    assert!(w.entries().await.is_empty());
    assert_eq!(head(&w).await, None);
}

#[tokio::test]
async fn an_empty_page_creates_no_row_and_no_head() {
    let w = world().await;
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let ids = ai_audit::append_computed_many(&mut tx, &[], w.clock.now())
        .await
        .expect("append nothing");
    tx.commit().await.unwrap();

    assert!(ids.is_empty());
    assert!(w.entries().await.is_empty());
    assert_eq!(head(&w).await, None);
}

#[tokio::test]
async fn a_page_moves_the_chain_head_once() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.other, ConsentAction::Granted).await;
    for statement in [
        "CREATE SEQUENCE head_moves",
        "CREATE FUNCTION count_head_move() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             PERFORM nextval('head_moves');
             RETURN NEW;
         END $$",
        "CREATE TRIGGER count_head_move BEFORE UPDATE ON ai_audit_chain_heads
         FOR EACH ROW EXECUTE FUNCTION count_head_move()",
    ] {
        sqlx::query(statement).execute(&w.pool).await.unwrap();
    }
    let weights = search_weights();
    let outcome = json!({ "rank": 1 });

    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let first = proof_of(&w, &mut tx, w.candidate, Purpose::AiScoring).await;
    let second = proof_of(&w, &mut tx, w.other, Purpose::AiScoring).await;
    ai_audit::append_computed_many(
        &mut tx,
        &[
            (&first, ranked(&weights, &outcome)),
            (&second, ranked(&weights, &outcome)),
        ],
        w.clock.now(),
    )
    .await
    .expect("append");
    tx.commit().await.unwrap();

    let moves: (i64, bool) = sqlx::query_as("SELECT last_value, is_called FROM head_moves")
        .fetch_one(&w.pool)
        .await
        .unwrap();
    assert_eq!(moves, (1, true));
}

#[tokio::test]
async fn erasing_a_ranked_candidate_keeps_the_chain_and_no_ranking_in_the_row() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    w.consent(w.other, ConsentAction::Granted).await;
    let weights = search_weights();
    let outcome = json!({ "rank": 424_242, "justification": "matched-rust-marker" });

    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let first = proof_of(&w, &mut tx, w.candidate, Purpose::AiScoring).await;
    let second = proof_of(&w, &mut tx, w.other, Purpose::AiScoring).await;
    ai_audit::append_computed_many(
        &mut tx,
        &[
            (&first, ranked(&weights, &outcome)),
            (&second, ranked(&weights, &outcome)),
        ],
        w.clock.now(),
    )
    .await
    .expect("append");
    tx.commit().await.unwrap();

    testing::anonymize_candidate(&w.pool, w.candidate, w.clock.now()).await;
    let reference = CandidateRef {
        business_unit_id: w.unit,
        candidate_id: w.candidate,
        at: w.clock.now(),
    };
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    ai_audit_provider()
        .erase(&mut tx, &reference, &CurrentKeys::default())
        .await
        .expect("erase");
    tx.commit().await.unwrap();

    let report = w.verify(w.org).await;
    assert!(report.verified, "{report:?}");
    assert_eq!(report.erased_entries, 1);
    let mut tx = scoped(&w.pool, w.org).await;
    let chained: String =
        sqlx::query_scalar("SELECT jsonb_agg(to_jsonb(l))::text FROM ai_scoring_audit_logs l")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    tx.commit().await.unwrap();
    // The rank as a JSON member, from jsonb or from JSON kept as text: bare digits can
    // also occur inside a random row hash.
    for rank in [": 424242", ":424242"] {
        assert!(!chained.contains(rank), "{chained}");
    }
    assert!(!chained.contains("matched-rust-marker"), "{chained}");
}

fn ai_audit_provider() -> &'static dyn CandidateDataProvider {
    *PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"ai_scoring_audit_logs"))
        .expect("the AI audit provider")
}

#[tokio::test]
async fn both_exports_of_a_computed_entry_show_the_search_kind_and_rrf_k() {
    let w = world().await;
    w.consent(w.candidate, ConsentAction::Granted).await;
    let weights = search_weights();
    let outcome = json!({ "rank": 1 });
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let proof = proof_of(&w, &mut tx, w.candidate, Purpose::AiScoring).await;
    ai_audit::append_computed(&mut tx, &proof, ranked(&weights, &outcome), w.clock.now())
        .await
        .expect("append");
    tx.commit().await.unwrap();

    let (_, token) = testing::insert_portal_session(
        &w.pool,
        w.org,
        w.unit,
        w.candidate,
        "ana@acme.test",
        w.clock.now(),
    )
    .await;
    let candidate =
        portal::sessions::authenticate(&w.pool, &testing::digest_keys(), &token, w.clock.as_ref())
            .await
            .unwrap()
            .unwrap();
    let user =
        testing::insert_user(&w.pool, w.org, "auditor@acme.test", OrgRole::Owner, None).await;
    let token = testing::insert_session(&w.pool, w.org, user, w.clock.now()).await;
    let staff = auth::sessions::resolve(&w.pool, &token, w.clock.now())
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();

    let reference = CandidateRef {
        business_unit_id: w.unit,
        candidate_id: w.candidate,
        at: w.clock.now(),
    };
    for audience in [
        ExportAudience::Candidate(candidate),
        ExportAudience::Staff(staff),
    ] {
        let mut tx = match &audience {
            ExportAudience::Candidate(principal) => principal
                .begin(&w.pool, portal::PortalAccess::Write, w.clock.as_ref())
                .await
                .unwrap()
                .unwrap(),
            ExportAudience::Staff(_) => testing::tenant_tx(&w.pool, w.org).await,
        };
        let actor = match &audience {
            ExportAudience::Candidate(_) => Actor::Candidate(w.candidate),
            ExportAudience::Staff(_) => Actor::User(user),
        };
        let document = testing::export_document(
            &mut tx,
            &reference,
            &Caller {
                audience: &audience,
                actor,
                trace_id: None,
            },
            ExportFor::NewRequest,
            &ExportContext {
                screening_hash_key: None,
                keys: &testing::digest_keys(),
                store: None,
                clock: w.clock.as_ref(),
                white_label_rpo: false,
                share_grant: None,
            },
        )
        .await
        .expect("export");
        tx.commit().await.unwrap();
        assert_eq!(
            document["ai_evaluations"][0]["weights"]["talent_search"],
            json!({ "kind": "structured", "rrf_k": 60 })
        );
    }
}
