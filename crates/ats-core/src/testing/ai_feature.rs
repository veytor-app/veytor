//! A test-only AI feature (ATS-002 S5 criterion 2): it scores a candidate through the three steps
//! of consent and privacy spec §7.2 and the gateway's fake provider, the way later epics' AI
//! features will. No production code calls it.
//!
//! Also the fixtures its tests share: ledger rows written as the portal writes them (candidate
//! row locked first), a raw audit row insert that skips the guard, and a way to change stored
//! chain rows as a table owner could. A raised minimum notice version is
//! [`super::notice_minimums::raised_min_notice_version`].

use std::sync::Arc;

use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::ai::{
    AiCallContext, CandidateCallError, CandidateRequest, Clock, FakeProvider, GatewaySettings,
    InMemoryUsageStore, JsonSchema, LlmGateway, NoFurtherCheck, ProviderConfig, ProviderKind,
    StaticCredentialResolver,
};
use crate::country_packs::{NoticeLocale, Purpose};
use crate::db::DbError;
use crate::ids::{AiAuditEntryId, BusinessUnitId, CandidateId, ConsentId, OrganizationId};
use crate::privacy::ai_audit::{
    self, ChainRow, CommitError, Committed, NewAiAuditEntry, NewScoreEntry, ScoreEmbeddings,
    WeightedCriterion, Weights,
};
use crate::privacy::ai_inputs;
use crate::privacy::audit::Actor;
use crate::privacy::consents::{
    ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity, next_occurred_at,
};
use crate::privacy::guard::{ConsentError, require_active_consent};
use crate::repo;
use crate::secret::Secret;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The feature's stable name in audit rows.
pub const FEATURE: &str = "test.score";
/// The gateway purpose of its calls; the fake provider's responses are keyed on it.
pub const LLM_PURPOSE: &str = "test.score";
/// The version of its instructions.
pub const PROMPT_VERSION: &str = "test-1";
/// The fake model every test gateway reports.
pub const FAKE_MODEL: &str = "fake-model";

const INSTRUCTIONS: &str = "Score the candidate from 0 to 100 against the criteria and quote \
                            the parts of the profile that back the score.";

/// The criteria and weights of the feature.
pub fn weights() -> Weights {
    Weights {
        talent_search: None,
        components: None,
        criteria: vec![
            WeightedCriterion {
                criterion_id: None,
                name: "experience".to_owned(),
                weight: 2,
            },
            WeightedCriterion {
                criterion_id: None,
                name: "location".to_owned(),
                weight: 1,
            },
        ],
    }
}

/// The schema of the feature's answer.
pub fn schema() -> JsonSchema {
    JsonSchema::new(json!({
        "type": "object",
        "required": ["score", "citations"],
        "properties": {
            "score": { "type": "integer", "minimum": 0, "maximum": 100 },
            "citations": { "type": "array", "items": { "type": "string" } }
        },
        "additionalProperties": false
    }))
    .expect("a valid schema")
}

/// A gateway over `fake` for every organization, on `clock`, whose rate and budget never stop a
/// test.
pub fn fake_gateway(fake: Arc<FakeProvider>, clock: Arc<dyn Clock>) -> LlmGateway {
    let settings = GatewaySettings {
        rate_per_minute: u32::MAX,
        monthly_token_budget: u64::MAX / 4,
        ..GatewaySettings::default()
    };
    let config = ProviderConfig {
        endpoint_source: crate::ai::EndpointSource::Operator,
        provider: ProviderKind::Fake,
        base_url: None,
        model: FAKE_MODEL.to_owned(),
        api_key: Secret::default(),
        embedding_model: None,
        account_generation: None,
    };
    LlmGateway::new(
        settings,
        Arc::new(StaticCredentialResolver::new(config)),
        Arc::new(InMemoryUsageStore::new()),
        clock,
    )
    .with_provider(fake)
}

/// What one scoring did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScoreOutcome {
    /// Scored and stored, with its audit row.
    Stored(AiAuditEntryId),
    /// The consent changed during the call: discarded.
    Discarded,
    /// No active consent at the start: no call, `ai.skipped_no_consent`.
    Skipped,
}

/// Why a scoring failed.
#[derive(Debug, thiserror::Error)]
pub enum ScoreError {
    #[error(transparent)]
    Consent(#[from] ConsentError),
    #[error(transparent)]
    Call(#[from] CandidateCallError),
    #[error(transparent)]
    Commit(#[from] CommitError),
    #[error(transparent)]
    Database(#[from] DbError),
}

/// The test feature: scores one candidate per call.
#[derive(Clone)]
pub struct ScoringFeature {
    pool: PgPool,
    gateway: LlmGateway,
    clock: Arc<dyn Clock>,
}

impl ScoringFeature {
    pub fn new(pool: PgPool, gateway: LlmGateway, clock: Arc<dyn Clock>) -> Self {
        let gateway = gateway.with_authorization_pool(pool.clone());
        Self {
            pool,
            gateway,
            clock,
        }
    }

    /// Scores the candidate of `unit` for `ai_scoring`, by `actor`, in the three steps of spec
    /// §7.2. Each step reads the time from the feature's clock when it begins.
    pub async fn score(
        &self,
        organization: OrganizationId,
        unit: BusinessUnitId,
        candidate: CandidateId,
        actor: Actor,
    ) -> Result<ScoreOutcome, ScoreError> {
        let scope = TenantScope::new(organization);
        let purpose = Purpose::AiScoring;

        // 1. The guard, the inputs, the ticket; commit.
        let mut tx = TenantTx::begin(&self.pool, &scope).await?;
        let now = self.clock.now();
        let proof = match require_active_consent(&mut tx, unit, candidate, purpose, now).await {
            Ok(proof) => proof,
            Err(ConsentError::NoActiveConsent { .. } | ConsentError::CandidateAnonymized) => {
                ai_audit::record_skip(&mut tx, unit, candidate, purpose, FEATURE, actor, None, now)
                    .await?;
                tx.commit().await?;
                return Ok(ScoreOutcome::Skipped);
            }
            Err(other) => return Err(other.into()),
        };
        let input = ai_inputs::profile(&mut tx, &proof).await?;
        // The proof ends with this transaction; only the ticket crosses to the call.
        let ticket = proof.ticket();
        tx.commit().await?;

        // 2. The call, outside any transaction.
        let ctx = AiCallContext {
            organization_id: organization.as_uuid(),
            purpose: LLM_PURPOSE,
            request_id: uuid::Uuid::new_v4().to_string(),
        };
        let completion = self
            .gateway
            .complete_for_candidate::<Value>(
                &ctx,
                &ticket,
                CandidateRequest {
                    instructions: INSTRUCTIONS.to_owned(),
                    inputs: vec![input],
                    image: None,
                    schema: schema(),
                    max_output_tokens: 300,
                },
                &NoFurtherCheck,
            )
            .await?;

        // 3. The guard again; store or discard; commit.
        let mut tx = TenantTx::begin(&self.pool, &scope).await?;
        let weights = weights();
        let outcome = completion.value.clone();
        let committed = ai_audit::commit(
            &mut tx,
            NewAiAuditEntry {
                completion: &completion,
                feature: FEATURE,
                prompt_version: PROMPT_VERSION,
                weights: &weights,
                outcome: &outcome,
            },
            actor,
            None,
            self.clock.now(),
        )
        .await?;
        tx.commit().await?;
        Ok(match committed {
            Committed::Stored(id) => ScoreOutcome::Stored(id),
            Committed::Discarded => ScoreOutcome::Discarded,
        })
    }
}

/// Appends a ledger row for the candidate of `unit` as the portal and the sweeper do: the
/// candidate's row locked `FOR UPDATE` first, and a time after the pair's latest row. A grant
/// gets `notice_version` and `expires_at`; the other actions keep the notice of the row they
/// follow. Returns the row.
#[allow(clippy::too_many_arguments)]
pub async fn append_consent(
    pool: &PgPool,
    organization: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    action: ConsentAction,
    notice_version: u32,
    expires_at: Option<Timestamp>,
    now: Timestamp,
) -> ConsentRecord {
    let mut tx = TenantTx::begin(pool, &TenantScope::new(organization))
        .await
        .expect("begin");
    repo::candidates::get_for_update(&mut tx, unit, candidate)
        .await
        .expect("lock the candidate")
        .expect("the candidate exists");
    let latest = repo::privacy_consents::latest(&mut tx, unit, candidate, purpose)
        .await
        .expect("read the latest row");
    let notice = match (action, &latest) {
        (ConsentAction::Granted, _) | (_, None) => NoticeIdentity {
            pack: "generic".to_owned(),
            version: notice_version,
            locale: NoticeLocale::EnUs,
            sha256: "a".repeat(64),
        },
        (_, Some(row)) => row.notice.clone(),
    };
    let record = ConsentRecord {
        id: ConsentId::new(),
        business_unit_id: unit,
        candidate_id: candidate,
        purpose,
        action,
        notice,
        source: ConsentSource::Portal,
        evidence_message_id: (action != ConsentAction::Expired)
            .then(|| "evidence@ats.veytor.test".to_owned()),
        expires_at: (action == ConsentAction::Granted)
            .then_some(expires_at)
            .flatten(),
        occurred_at: next_occurred_at(latest.map(|row| row.occurred_at), now),
    };
    repo::privacy_consents::append(&mut tx, &record)
        .await
        .expect("append the ledger row");
    tx.commit().await.expect("commit");
    record
}

/// Inserts an audit row for `consent_id` without the guard, the way a bug or a direct SQL session
/// would: only the database's own checks run. Returns the SQLSTATE and message on refusal.
pub async fn try_insert_ai_audit_row(
    pool: &PgPool,
    organization: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    consent_id: ConsentId,
) -> Result<(), String> {
    let mut tx = TenantTx::begin(pool, &TenantScope::new(organization))
        .await
        .expect("begin");
    let result = sqlx::query(
        "INSERT INTO ai_scoring_audit_logs (
             id, organization_id, business_unit_id, candidate_id, purpose, consent_id, feature,
             llm_purpose, provider, model, prompt_version, weights, input_digest, payload_digest,
             usage_record_id, request_id, occurred_at, chain_version, chain_seq, prev_hash,
             row_hash)
         VALUES (gen_random_uuid(), $1, $2, $3, 'ai_scoring', $4, 'test.score', 'test.score',
             'fake', 'fake-model', 'test-1', '{}', $5, $5, gen_random_uuid(), '', now(), 1,
             1000000, $5, $5)",
    )
    .bind(organization.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(consent_id.as_uuid())
    .bind(&[0u8; 32][..])
    .execute(tx.conn())
    .await;
    match result {
        Ok(_) => {
            tx.commit().await.expect("commit");
            Ok(())
        }
        Err(sqlx::Error::Database(db)) => Err(format!(
            "{}: {}",
            db.code().unwrap_or_default(),
            db.message()
        )),
        Err(other) => Err(other.to_string()),
    }
}

/// Runs `sql` in system scope with the append-only triggers of `ai_scoring_audit_logs`
/// disabled, as the table's owner can (ADR 0004 §3), then enables them again. Verification must
/// detect what it changes.
pub async fn tamper_with_ai_audit_log(pool: &PgPool, sql: &str) {
    let mut tx = SystemTx::begin(pool).await.expect("begin");
    sqlx::raw_sql(
        "ALTER TABLE ai_scoring_audit_logs DISABLE TRIGGER ai_scoring_audit_logs_append_only",
    )
    .execute(tx.conn())
    .await
    .expect("disable the trigger");
    sqlx::raw_sql(sql)
        .execute(tx.conn())
        .await
        .expect("change the stored rows");
    sqlx::raw_sql(
        "ALTER TABLE ai_scoring_audit_logs ENABLE TRIGGER ai_scoring_audit_logs_append_only",
    )
    .execute(tx.conn())
    .await
    .expect("enable the trigger");
    tx.commit().await.expect("commit");
}

/// Appends a row as the version 1 writer did: its criterion `rust` is recorded by name.
pub async fn append_version_1_row(
    pool: &PgPool,
    organization: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    consent: ConsentId,
    now: Timestamp,
) -> AiAuditEntryId {
    let mut tx = super::tenant_tx(pool, organization).await;
    let head = repo::ai_audit::lock_head(&mut tx).await.expect("head");
    let id = AiAuditEntryId::new();
    let (salt, outcome) = ([9; 32], r#"{"score":80}"#);
    let mut row = ChainRow {
        id: id.as_uuid(),
        organization_id: organization.as_uuid(),
        business_unit_id: unit.as_uuid(),
        candidate_id: candidate.as_uuid(),
        purpose: "ai_scoring".to_owned(),
        consent_id: consent.as_uuid(),
        feature: "resume.parse".to_owned(),
        llm_purpose: "resume.extract".to_owned(),
        provider: "fake".to_owned(),
        model: FAKE_MODEL.to_owned(),
        prompt_version: "1".to_owned(),
        weights: r#"{"criteria":[{"name":"rust","weight":3}]}"#.to_owned(),
        input_digest: [7; 32],
        payload_digest: ai_audit::keyed_digest(&salt, outcome.as_bytes()),
        usage_record_id: Some(uuid::Uuid::new_v4()),
        request_id: String::new(),
        occurred_at_micros: now.as_microsecond(),
        chain_version: 1,
        chain_seq: head.chain_seq + 1,
        prev_hash: head.row_hash,
        row_hash: [0; 32],
    };
    row.row_hash = row.compute_hash().expect("version 1 encodes");
    repo::ai_audit::append(&mut tx, &row).await.expect("row");
    repo::ai_audit::insert_payload(&mut tx, unit, candidate, id, outcome, &salt)
        .await
        .expect("payload");
    tx.commit().await.expect("commit");
    id
}

/// Appends a `fit.score` entry that records `criterion` by ID. Its erasable payload names it
/// `name`. The candidate needs an active `ai_scoring` consent.
pub async fn append_score_of_criterion(
    pool: &PgPool,
    organization: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    (criterion, name): (uuid::Uuid, &str),
    now: Timestamp,
) -> AiAuditEntryId {
    let weights = Weights {
        components: None,
        talent_search: None,
        criteria: vec![WeightedCriterion {
            criterion_id: Some(criterion),
            name: String::new(),
            weight: 100,
        }],
    };
    let mut names = serde_json::Map::new();
    names.insert(criterion.to_string(), name.into());
    let outcome = json!({ "criteria": names });
    let mut tx = super::tenant_tx(pool, organization).await;
    let proof = require_active_consent(&mut tx, unit, candidate, Purpose::AiScoring, now)
        .await
        .expect("consent");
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
            resume_parse_id: uuid::Uuid::from_u128(2),
            outcome: &outcome,
        },
        now,
    )
    .await
    .expect("append");
    tx.commit().await.expect("commit");
    id
}

/// Removes the payload of `entry`, as erasing its candidate does.
pub async fn erase_payload(pool: &PgPool, organization: OrganizationId, entry: AiAuditEntryId) {
    let mut tx = super::tenant_tx(pool, organization).await;
    sqlx::query("DELETE FROM ai_audit_payloads WHERE organization_id = $1 AND entry_id = $2")
        .bind(organization.as_uuid())
        .bind(entry.as_uuid())
        .execute(tx.conn())
        .await
        .expect("erase");
    tx.commit().await.expect("commit");
}
