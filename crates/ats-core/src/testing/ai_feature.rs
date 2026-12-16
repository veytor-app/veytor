//! A test-only AI feature (ATS-002 S5 criterion 2): it scores a candidate through the three steps
//! of consent and privacy spec §7.2 and the gateway's fake provider, the way later epics' AI
//! features will. No production code calls it.
//!
//! Also the fixtures its tests share: ledger rows written as the portal writes them (candidate
//! row locked first), a raised minimum notice version, a raw audit row insert that skips the
//! guard, and a way to change stored chain rows as a table owner could.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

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
    self, CommitError, Committed, NewAiAuditEntry, WeightedCriterion, Weights,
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
        criteria: vec![
            WeightedCriterion {
                name: "experience".to_owned(),
                weight: 2,
            },
            WeightedCriterion {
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

static RAISED_MIN_NOTICE_VERSIONS: Mutex<BTreeMap<(OrganizationId, Purpose), u32>> =
    Mutex::new(BTreeMap::new());

/// Raises the minimum notice version the consent guard accepts for `purpose` in `organization`
/// to `version`, as a Country Pack release that raises it would. Grants for older notices stop
/// being active. Affects only that organization.
pub fn raise_min_notice_version(organization: OrganizationId, purpose: Purpose, version: u32) {
    RAISED_MIN_NOTICE_VERSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert((organization, purpose), version);
}

/// The minimum a test raised for `organization` and `purpose`, if any.
pub(crate) fn raised_min_notice_version(
    organization: OrganizationId,
    purpose: Purpose,
) -> Option<u32> {
    RAISED_MIN_NOTICE_VERSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&(organization, purpose))
        .copied()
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
