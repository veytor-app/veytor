//! The talent index jobs (talent pool search spec §§6.1, 7.7; ADR 0012 sections 1 and 5): the
//! refresh of one profile, its purge, the backfill, and the daily repair.

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use sha2::{Digest as _, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::ai::{
    AiCallContext, AttemptCheck, AttemptRefusal, BoxFuture, CandidateCallError,
    CandidateEmbeddings, Clock, LlmError, LlmGateway, RefusalReason,
};
use crate::candidates::identity::DigestKeys;
use crate::country_packs::{CountryCode, Purpose};
use crate::db::DbError;
use crate::geo::PostalGeocoder;
use crate::ids::{BusinessUnitId, CandidateId, ConsentId, OrganizationId};
use crate::llm_credentials::DbCredentialResolver;
use crate::privacy::ai_audit;
use crate::privacy::ai_inputs;
use crate::privacy::audit::{Actor, AuditEvent, DispatchedCall, NewAuditEntry, Subject};
use crate::privacy::guard::{ConsentError, ConsentProof, ConsentTicket, require_active_consent};
use crate::repo::candidates::Candidate;
use crate::repo::{self, tenant_sql};
use crate::resumes::ParsedProfile;
use crate::resumes::hooks::eligible_documents;
use crate::resumes::profile::{Month, experience_months};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

use super::hnsw::{self, IndexPolicy};
use super::queue::{
    self, BACKFILL_QUEUE, BackfillInput, MAINTAIN_QUEUE, MaintainInput, PurgeTalentInput,
    REDISCOVERY_QUEUE, REFRESH_QUEUE, RediscoveryInput, RefreshInput,
};
use super::sanitize::{self, ProfileInputs};
use super::{LocationSource, TextConfig};

/// The version of the profile's weights, configuration, sanitizing and skill keys. Raising it
/// backfills every organization.
pub const INDEX_VERSION: i16 = 1;
/// The refreshes of one candidate that may discard their result before the chain ends and leaves
/// the candidate to the repair sweep.
const MAX_DISCARDS: u8 = 3;
/// The refusals by the rate limit that end a chain of retries. The repair sweep takes the candidate
/// up again: it does not see pending retries, so a chain that outlived a day would get a second one
/// beside it.
const MAX_REFUSALS: u8 = 8;
/// The candidates one backfill batch enqueues, and the shortest pause before the next one.
pub const BACKFILL_BATCH: i64 = 200;
pub const BACKFILL_DELAY: Duration = Duration::from_secs(30);
/// The most a refresh the rate limit refused the first time waits beyond `retry_after`, at random,
/// so refused refreshes do not all come back in the same second. It doubles with each refusal, up
/// to [`RATE_RETRY_MAX`], so that many of them spread out and leave calls to parsing and scoring.
const RATE_RETRY_JITTER: Duration = Duration::from_secs(60);
const RATE_RETRY_MAX: Duration = Duration::from_secs(3600);
/// The most the random part is after `refused` earlier refusals.
fn rate_retry_window(refused: u8) -> Duration {
    let doubled = 2_u32.saturating_pow(u32::from(refused));
    RATE_RETRY_JITTER
        .saturating_mul(doubled)
        .min(RATE_RETRY_MAX)
}

fn rate_retry_delay(retry_after: Duration, refused: u8, random: u128) -> Duration {
    let jitter = random % rate_retry_window(refused).as_micros();
    retry_after + Duration::from_micros(jitter as u64)
}

/// A backfill that enqueued nothing for this long has lost its task and is started again.
const BACKFILL_STALE: Duration = Duration::from_secs(24 * 3600);
/// How long a provider call may take before another refresh may make it again.
const CLAIM_LEASE: Duration = Duration::from_secs(600);
/// How soon a refresh looks again while another one is calling the provider for the same input.
const CLAIM_WAIT: Duration = Duration::from_secs(30);
/// How long a cached query embedding stays without a use, and the rows one statement deletes.
const CACHE_UNUSED: Duration = Duration::from_secs(30 * 24 * 3600);
const CACHE_BATCH: i64 = 1_000;
/// The refreshes and the purges one daily repair of an organization enqueues, unless configured.
pub const DEFAULT_REPAIR_BATCH: u32 = 2_000;
/// How often a rediscovery run renews its claim, well inside the claim's lease.
pub const DEFAULT_LEASE_RENEWAL: Duration = Duration::from_secs(40);

const EMBED_PURPOSE: &str = "talent.embed";
/// The tries of the transaction that ends a dispatched call.
const FINALIZE_TRIES: u32 = 5;

/// The job could not finish and the queue runs it again. Fixed text: it is logged.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a talent index job needs a retry")]
pub struct Retry(
    /// The SQLSTATE of the database failure behind it, when the database reported one.
    pub Option<String>,
);

fn sqlstate(error: &sqlx::Error) -> Option<String> {
    Some(error.as_database_error()?.code()?.into_owned())
}

impl From<DbError> for Retry {
    fn from(error: DbError) -> Self {
        Retry(match &error {
            DbError::LockTimeout => Some("55P03".to_owned()),
            DbError::BudgetExceeded => Some("57014".to_owned()),
            DbError::Unavailable(source) => sqlstate(source),
            DbError::Query(source) => source.downcast_ref().and_then(sqlstate),
            _ => None,
        })
    }
}

impl From<sqlx::Error> for Retry {
    fn from(error: sqlx::Error) -> Self {
        Retry(sqlstate(&error))
    }
}

/// What embeds a profile.
#[derive(Clone)]
pub struct TalentAi {
    pub gateway: LlmGateway,
    /// The embedding configuration of each organization, for the commit fence.
    pub credentials: Arc<DbCredentialResolver>,
}

/// What the talent index jobs need.
#[derive(Clone)]
pub struct TalentJobs {
    pub pool: PgPool,
    pub keys: DigestKeys,
    /// `None` without an LLM gateway: profiles are stored without embeddings.
    pub ai: Option<TalentAi>,
    pub geocoder: Arc<dyn PostalGeocoder>,
    pub clock: Arc<dyn Clock>,
    pub lock_timeout: Duration,
    pub repair_batch: u32,
    /// Which scopes get a dedicated vector index.
    pub index_policy: IndexPolicy,
    /// `TALENT_AI_AUDIT_ENTRIES_PER_MINUTE_PER_ORG`, which a rediscovery run shares with search.
    pub audit_entries_per_minute: u32,
    /// How often a rediscovery run renews its claim while the provider has not answered.
    pub lease_renewal: Duration,
    /// `TALENT_SEARCH_STATEMENT_TIMEOUT_MS`, which also bounds the ranking of a rediscovery run.
    pub statement_timeout: Duration,
}

/// The active grants of both purposes.
struct Grants {
    pool: ConsentProof,
    ai: ConsentProof,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GrantIds {
    pool: ConsentId,
    ai: ConsentId,
}

impl Grants {
    fn ids(&self) -> GrantIds {
        GrantIds {
            pool: self.pool.consent_id(),
            ai: self.ai.consent_id(),
        }
    }
}

struct Location {
    country: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    source: Option<LocationSource>,
}

/// What a profile is built from. Candidate PII, so there is no `Debug`.
struct Sources {
    parse: Uuid,
    inputs: ProfileInputs,
    text_config: TextConfig,
    experience_months: i32,
    location: Location,
    /// `built_from_digest` (§5.1).
    digest: [u8; 32],
}

/// The stored embedding of a profile.
struct StoredEmbedding {
    text_digest: Vec<u8>,
    config_digest: String,
    dimensions: i32,
    grants: (Uuid, Uuid),
}

struct StoredProfile {
    digest: Vec<u8>,
    grants: (Uuid, Uuid),
    embedding: Option<StoredEmbedding>,
}

/// The provider call a refresh has to make, after its first transaction committed.
struct Call {
    claim: Uuid,
    ticket: ConsentTicket,
    pool_ticket: ConsentTicket,
    input: ai_inputs::CandidateAiInput,
}

struct Prepared {
    grants: GrantIds,
    parse: Uuid,
    digest: [u8; 32],
}

/// The check of every outbound attempt beyond the `ai_scoring` grant: the candidate is still in
/// the talent pool under the grant the call began with.
struct StillInPool<'a> {
    grant: &'a ConsentTicket,
    clock: &'a dyn Clock,
}

impl AttemptCheck for StillInPool<'_> {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        _proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            let grant = active(
                tx,
                self.grant.business_unit_id(),
                self.grant.candidate_id(),
                Purpose::TalentPool,
                self.clock.now(),
            )
            .await
            .map_err(AttemptRefusal::Unavailable)?;
            match grant {
                Some(proof) if proof.matches(self.grant) => Ok(()),
                _ => Err(AttemptRefusal::Refused("talent_pool_consent")),
            }
        })
    }
}

/// The active grant of `purpose`, under the candidate lock, or `None`.
async fn active(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    now: Timestamp,
) -> Result<Option<ConsentProof>, DbError> {
    match require_active_consent(tx, unit, candidate, purpose, now).await {
        Ok(proof) => Ok(Some(proof)),
        Err(
            ConsentError::NoActiveConsent { .. }
            | ConsentError::CandidateAnonymized
            | ConsentError::NotFound,
        ) => Ok(None),
        Err(ConsentError::Database(error)) => Err(error),
        Err(other @ ConsentError::ProofFromAnotherTransaction) => {
            Err(DbError::Query(Box::new(other)))
        }
    }
}

async fn both(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<Option<Grants>, DbError> {
    let Some(pool) = active(tx, unit, candidate, Purpose::TalentPool, now).await? else {
        return Ok(None);
    };
    let Some(ai) = active(tx, unit, candidate, Purpose::AiScoring, now).await? else {
        return Ok(None);
    };
    Ok(Some(Grants { pool, ai }))
}

fn digest_of(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part);
    }
    hash.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl TalentJobs {
    pub(super) async fn begin(&self, organization: OrganizationId) -> Result<TenantTx, DbError> {
        TenantTx::begin_guarded(
            &self.pool,
            &TenantScope::new(organization),
            self.lock_timeout,
        )
        .await
    }

    /// The time between two refreshes of a backfill or a repair, which together take at most
    /// half of the organization's AI calls a minute (at least one) and leave the rest to parsing
    /// and scoring. `None` without an embedding configuration: a refresh then calls nobody.
    async fn pace(&self, tx: &mut TenantTx) -> Result<Option<Duration>, Retry> {
        let Some(ai) = &self.ai else {
            return Ok(None);
        };
        let configured = ai
            .credentials
            .embedding_configuration(tx)
            .await
            .map_err(|_| Retry(None))?;
        Ok(configured.map(|_| {
            let a_minute = u64::from(ai.gateway.rate_per_minute() / 2).max(1);
            Duration::from_micros(60_000_000_u64.div_ceil(a_minute))
        }))
    }

    /// The latest succeeded parse of an eligible document under the active `ai_scoring` grant (by
    /// receipt, then creation: §5.1), and everything a profile is computed from.
    async fn sources(
        &self,
        tx: &mut TenantTx,
        holder: &Candidate,
        ai_grant: ConsentId,
    ) -> Result<Option<Sources>, DbError> {
        let documents: Vec<Uuid> = eligible_documents(tx, &self.keys, holder)
            .await?
            .into_iter()
            .map(|document| document.id)
            .collect();
        let Some(row) = sqlx::query(&tenant_sql(
            "SELECT id, source_text, parsed_profile_json::text AS profile,
                 to_char(received_on, 'YYYY-MM') AS received
             FROM resume_parses
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
               AND document_id = ANY($4) AND status = 'succeeded' AND consent_grant_id = $5
             ORDER BY received_on DESC, created_at DESC, id DESC
             LIMIT 1",
        ))
        .bind(tx.organization_id().as_uuid())
        .bind(holder.business_unit_id.as_uuid())
        .bind(holder.id.as_uuid())
        .bind(&documents)
        .bind(ai_grant.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        else {
            return Ok(None);
        };
        let parse_id: Uuid = row.try_get("id")?;
        let unreadable = || DbError::Query("a parse holds no readable profile".into());
        let parse: ParsedProfile = serde_json::from_str(
            &row.try_get::<Option<String>, _>("profile")?
                .ok_or_else(unreadable)?,
        )
        .map_err(|_| unreadable())?;
        let received =
            Month::parse(&row.try_get::<String, _>("received")?).ok_or_else(unreadable)?;
        let source_text: Option<String> = row.try_get("source_text")?;
        let inputs =
            sanitize::profile(&parse, source_text.as_deref().unwrap_or_default(), received);
        let text_config = TextConfig::for_locale(holder.locale.as_str());
        let unit_country: String = sqlx::query_scalar(&tenant_sql(
            "SELECT country_code FROM business_units
             WHERE /*tenant*/organization_id = $1 AND id = $2",
        ))
        .bind(tx.organization_id().as_uuid())
        .bind(holder.business_unit_id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        let location = self.locate(holder, &parse, CountryCode::parse(&unit_country));
        let coordinate = |value: Option<f64>| value.map_or_else(String::new, |v| v.to_string());
        let digest = digest_of(&[
            &INDEX_VERSION.to_be_bytes(),
            text_config.as_str().as_bytes(),
            inputs.skills.as_bytes(),
            inputs.titles.as_bytes(),
            inputs.employers.as_bytes(),
            inputs.source_text.as_bytes(),
            inputs.skill_keys.join("\n").as_bytes(),
            inputs.embedded.as_bytes(),
            location.country.as_deref().unwrap_or_default().as_bytes(),
            coordinate(location.latitude).as_bytes(),
            coordinate(location.longitude).as_bytes(),
            location
                .source
                .map_or("", LocationSource::as_str)
                .as_bytes(),
            parse_id.as_bytes(),
        ]);
        Ok(Some(Sources {
            parse: parse_id,
            experience_months: i32::try_from(experience_months(&parse, received))
                .unwrap_or(i32::MAX),
            inputs,
            text_config,
            location,
            digest,
        }))
    }

    /// The candidate's own postal code, else the one of the resume (resume matching spec §6.5). The
    /// unit's country reads a code that has no other one, as the distance on the card does.
    fn locate(
        &self,
        holder: &Candidate,
        parse: &ParsedProfile,
        unit_country: Option<CountryCode>,
    ) -> Location {
        let resume_country = parse
            .location
            .country_code
            .as_deref()
            .and_then(CountryCode::parse);
        let found = match holder.postal_code.as_deref() {
            Some(code) => holder
                .country
                .or(unit_country)
                .and_then(|country| self.geocoder.locate(country, code))
                .map(|at| (at, LocationSource::Candidate)),
            None => parse
                .location
                .postal_code
                .as_deref()
                .zip(resume_country.or(holder.country).or(unit_country))
                .and_then(|(code, country)| self.geocoder.locate(country, code))
                .map(|at| (at, LocationSource::Resume)),
        };
        Location {
            country: holder
                .country
                .or(resume_country)
                .map(|country| country.as_str().to_owned()),
            latitude: found.map(|(at, _)| at.latitude),
            longitude: found.map(|(at, _)| at.longitude),
            source: found.map(|(_, source)| source),
        }
    }

    /// Rebuilds one candidate's profile (§6.1 step 2). A candidate who is not in the pool changes
    /// nothing; one with no usable parse keeps no profile (§6.1 step 3).
    pub async fn refresh(&self, input: RefreshInput) -> Result<(), Retry> {
        let organization = OrganizationId::from_uuid(input.organization_id);
        let unit = BusinessUnitId::from_uuid(input.business_unit_id);
        let candidate = CandidateId::from_uuid(input.candidate_id);

        // (a) Guard both, read the inputs, and take the claim on a provider call.
        let mut tx = self.begin(organization).await?;
        let Some(grants) = both(&mut tx, unit, candidate, self.clock.now()).await? else {
            return Ok(());
        };
        let Some(holder) = repo::candidates::get(&mut tx, unit, candidate).await? else {
            return Ok(());
        };
        let Some(sources) = self
            .sources(&mut tx, &holder, grants.ai.consent_id())
            .await?
        else {
            tx.commit().await?;
            return self.remove_unsourced(organization, unit, candidate).await;
        };
        let stored = stored_profile(&mut tx, unit, candidate).await?;
        let configuration = match &self.ai {
            Some(ai) => ai
                .credentials
                .embedding_configuration(&mut tx)
                .await
                .map_err(|_| Retry(None))?,
            None => None,
        };
        let prepared = Prepared {
            grants: grants.ids(),
            parse: sources.parse,
            digest: sources.digest,
        };
        let text_digest: [u8; 32] = Sha256::digest(sources.inputs.embedded.as_bytes()).into();
        let embed = configuration.filter(|_| !sources.inputs.embedded.is_empty());
        let current_grants = (
            grants.pool.consent_id().as_uuid(),
            grants.ai.consent_id().as_uuid(),
        );
        let reusable = stored
            .as_ref()
            .and_then(|profile| profile.embedding.as_ref())
            .is_some_and(|found| {
                found.text_digest == text_digest
                    && found.grants == current_grants
                    && embed.as_ref().is_some_and(|configuration| {
                        usize::try_from(found.dimensions)
                            .is_ok_and(|d| configuration.digest(d) == found.config_digest)
                    })
            });
        let unchanged = stored.as_ref().is_some_and(|profile| {
            profile.digest == sources.digest
                && profile.grants == current_grants
                && (reusable || embed.is_none() && profile.embedding.is_none())
        });
        if unchanged {
            // The repair takes the oldest profiles first, and one with no text to embed never
            // gets an embedding: it goes to the back, or it would be taken for ever.
            if sources.inputs.embedded.is_empty() {
                touch_profile(&mut tx, unit, candidate, self.clock.now()).await?;
                tx.commit().await?;
            }
            return Ok(());
        }
        let call = match embed.filter(|_| !reusable) {
            Some(configuration) => {
                let claimed = digest_of(&[
                    &sources.digest,
                    current_grants.0.as_bytes(),
                    current_grants.1.as_bytes(),
                    configuration.digest(0).as_bytes(),
                ]);
                let Some(claim) = self.claim(&mut tx, unit, candidate, &claimed).await? else {
                    queue::enqueue(tx.conn(), REFRESH_QUEUE, &input, CLAIM_WAIT).await?;
                    tx.commit().await?;
                    return Ok(());
                };
                Some(Call {
                    claim,
                    input: ai_inputs::talent_profile(&mut tx, &grants.ai, &sources.inputs.embedded)
                        .map_err(|_| Retry(None))?,
                    ticket: grants.ai.ticket(),
                    pool_ticket: grants.pool.ticket(),
                })
            }
            None => None,
        };
        tx.commit().await?;

        // (b) The provider call, outside any transaction.
        let Some(call) = call else {
            return self.commit(input, &prepared, None).await;
        };
        let ctx = AiCallContext {
            organization_id: organization.as_uuid(),
            purpose: EMBED_PURPOSE,
            request_id: Uuid::new_v4().to_string(),
        };
        let check = StillInPool {
            grant: &call.pool_ticket,
            clock: self.clock.as_ref(),
        };
        let gateway = &self.ai.as_ref().ok_or(Retry(None))?.gateway;
        let outcome = gateway
            .embed_for_candidate(&ctx, &call.ticket, vec![call.input], &check)
            .await;
        let answer = match outcome {
            Ok(embeddings) => Answer::Embedded(Box::new(embeddings), text_digest),
            // No embedding is not a failure (§6.1 step 4). What was sent is recorded all the same.
            Err(CandidateCallError::AttemptRefused { reason, sent }) => match reason {
                RefusalReason::Consent | RefusalReason::Feature(_) => Answer::Failed {
                    code: "attempt_refused",
                    dispatched: !sent.is_empty(),
                    sent,
                },
                RefusalReason::Superseded => Answer::Superseded(sent),
            },
            Err(CandidateCallError::AfterDispatch { sent, .. }) => Answer::failed(sent),
            Err(CandidateCallError::AuthorizationUnavailable { sent }) => Answer::failed(sent),
            Err(CandidateCallError::AccountingUnavailable { sent }) => Answer::failed(sent),
            Err(CandidateCallError::Llm(LlmError::Storage(_))) => {
                self.release(organization, call.claim).await?;
                return Err(Retry(None));
            }
            // The minute's calls are used up and nothing was sent.
            Err(CandidateCallError::Llm(LlmError::RateLimited { retry_after })) => {
                Answer::RateLimited(retry_after)
            }
            Err(_) => Answer::None,
        };
        self.finish(input, &prepared, call.claim, &answer).await
    }

    /// Stores the result of a call. A call that was dispatched is never made again because this
    /// failed: the same result is committed again here, and one that still cannot be is left.
    async fn finish(
        &self,
        input: RefreshInput,
        prepared: &Prepared,
        claim: Uuid,
        answer: &Answer,
    ) -> Result<(), Retry> {
        for tries in 1..=FINALIZE_TRIES {
            match self.commit(input, prepared, Some((claim, answer))).await {
                Ok(()) => return Ok(()),
                Err(_) if tries < FINALIZE_TRIES => {
                    let jitter = u64::from(Uuid::new_v4().as_bytes()[0]);
                    tokio::time::sleep(Duration::from_millis(100 * u64::from(tries) + jitter))
                        .await;
                }
                Err(error) if !answer.dispatched() => return Err(error),
                Err(_) => tracing::error!(
                    parse_id = %prepared.parse,
                    "a dispatched profile embedding could not be finalized"
                ),
            }
        }
        Ok(())
    }

    /// Deletes the profile of a candidate who has no parse to build one from, looking again under
    /// the candidate's row.
    async fn remove_unsourced(
        &self,
        organization: OrganizationId,
        unit: BusinessUnitId,
        candidate: CandidateId,
    ) -> Result<(), Retry> {
        let mut tx = self.begin(organization).await?;
        let Some(holder) = repo::candidates::get_for_update(&mut tx, unit, candidate).await? else {
            return Ok(());
        };
        let Some(grants) = both(&mut tx, unit, candidate, self.clock.now()).await? else {
            return Ok(());
        };
        if self
            .sources(&mut tx, &holder, grants.ai.consent_id())
            .await?
            .is_none()
        {
            delete_profile(&mut tx, unit, candidate).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The lease on the provider call of one input; `None` while another refresh holds it.
    async fn claim(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
        input_digest: &[u8; 32],
    ) -> Result<Option<Uuid>, DbError> {
        let now = self.clock.now().as_microsecond();
        let lease = i64::try_from(CLAIM_LEASE.as_micros()).unwrap_or(i64::MAX);
        Ok(sqlx::query_scalar(
            "INSERT INTO talent_refresh_claims AS c (organization_id, business_unit_id,
                 candidate_id, input_digest, claim_id, claimed_until)
             VALUES ($1, $2, $3, $4, $5, to_timestamp($7::float8 / 1000000))
             ON CONFLICT (organization_id, business_unit_id, candidate_id) DO UPDATE
                 SET input_digest = excluded.input_digest, claim_id = excluded.claim_id,
                     claimed_until = excluded.claimed_until
                 WHERE c.input_digest <> excluded.input_digest
                    OR c.claimed_until <= to_timestamp($6::float8 / 1000000)
             RETURNING claim_id",
        )
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(&input_digest[..])
        .bind(Uuid::new_v4())
        .bind(now as f64)
        .bind(now.saturating_add(lease) as f64)
        .fetch_optional(tx.conn())
        .await?)
    }

    async fn release(&self, organization: OrganizationId, claim: Uuid) -> Result<(), DbError> {
        let mut tx = self.begin(organization).await?;
        release_in(&mut tx, claim).await?;
        tx.commit().await
    }

    /// (c) One guarded transaction: under the candidate's row, the sources are read again, and
    /// the result is stored only while nothing it came from has changed.
    async fn commit(
        &self,
        input: RefreshInput,
        prepared: &Prepared,
        called: Option<(Uuid, &Answer)>,
    ) -> Result<(), Retry> {
        let organization = OrganizationId::from_uuid(input.organization_id);
        let unit = BusinessUnitId::from_uuid(input.business_unit_id);
        let candidate = CandidateId::from_uuid(input.candidate_id);
        let mut tx = self.begin(organization).await?;
        let Some(holder) = repo::candidates::get_for_update(&mut tx, unit, candidate).await? else {
            return Ok(());
        };
        let now = self.clock.now();
        let pool = active(&mut tx, unit, candidate, Purpose::TalentPool, now).await?;
        let ai = active(&mut tx, unit, candidate, Purpose::AiScoring, now).await?;
        let answer = match called {
            Some((claim, answer)) => {
                release_in(&mut tx, claim).await?;
                // One outcome per call, also when a commit whose reply was lost is tried again.
                if answer.dispatched()
                    && !claim_call(&mut tx, prepared.parse, &call_key(claim), now).await?
                {
                    return Ok(());
                }
                answer
            }
            None => &Answer::None,
        };
        let call = called.map(|(claim, answer)| DispatchedCall {
            parse_id: prepared.parse,
            attempt_key: call_key(claim),
            usage_record_ids: answer.sent().to_vec(),
            evaluation: None,
        });
        let dispatched = call.filter(|_| answer.dispatched());
        let pool_kept = pool
            .as_ref()
            .is_some_and(|proof| proof.consent_id() == prepared.grants.pool);
        let ai_kept = ai
            .as_ref()
            .is_some_and(|proof| proof.consent_id() == prepared.grants.ai);
        let (Some(pool), Some(ai), true) = (pool, ai, pool_kept && ai_kept) else {
            if let Some(call) = dispatched {
                let (purpose, began) = if pool_kept {
                    (Purpose::AiScoring, prepared.grants.ai)
                } else {
                    (Purpose::TalentPool, prepared.grants.pool)
                };
                let latest = repo::privacy_consents::latest(&mut tx, unit, candidate, purpose)
                    .await?
                    .map(|row| row.id);
                let event = AuditEvent::AiDiscardedConsentChanged {
                    purpose,
                    feature: ai_audit::TALENT_PROFILE_FEATURE,
                    consent_id: began,
                    latest_consent_id: latest,
                    call: Some(call),
                };
                record(&mut tx, unit, candidate, event, now).await?;
            }
            // A new pair of grants has its own refresh, enqueued with each grant.
            tx.commit().await?;
            return Ok(());
        };
        let grants = Grants { pool, ai };
        let sources = self
            .sources(&mut tx, &holder, grants.ai.consent_id())
            .await?
            .filter(|sources| sources.digest == prepared.digest);
        let fenced = match answer {
            Answer::Embedded(embeddings, _) => {
                let ai = self.ai.as_ref().ok_or(Retry(None))?;
                ai.credentials
                    .lock_embedding_configuration(&mut tx)
                    .await
                    .map_err(|_| Retry(None))?
                    .is_some_and(|configuration| {
                        configuration.digest(embeddings.embeddings.dimensions)
                            == embeddings.embeddings.config_digest
                    })
            }
            _ => true,
        };
        if sources.is_none() {
            // The inputs changed, or nothing is left to build a profile from.
            let current = self
                .sources(&mut tx, &holder, grants.ai.consent_id())
                .await?;
            if current.is_none() {
                delete_profile(&mut tx, unit, candidate).await?;
            }
        }
        let Some(sources) = sources.filter(|_| fenced) else {
            if let Some(call) = dispatched {
                let event = AuditEvent::AiDiscardedSuperseded {
                    purpose: Purpose::AiScoring,
                    feature: ai_audit::TALENT_PROFILE_FEATURE,
                    call,
                };
                record(&mut tx, unit, candidate, event, now).await?;
            }
            if input.attempt + 1 < MAX_DISCARDS {
                let next = RefreshInput {
                    attempt: input.attempt + 1,
                    ..input
                };
                queue::enqueue(tx.conn(), REFRESH_QUEUE, &next, Duration::ZERO).await?;
            }
            tx.commit().await?;
            return Ok(());
        };
        let profile = upsert_profile(&mut tx, unit, candidate, &grants, &sources, now).await?;
        // An embedding of another text or of other grants must not be found any more.
        let text_digest: [u8; 32] = Sha256::digest(sources.inputs.embedded.as_bytes()).into();
        sqlx::query(&tenant_sql(
            "DELETE FROM talent_profile_embeddings
             WHERE /*tenant*/organization_id = $1 AND talent_profile_id = $2
               AND (text_digest <> $3 OR talent_pool_grant_id <> $4 OR ai_scoring_grant_id <> $5)",
        ))
        .bind(organization.as_uuid())
        .bind(profile)
        .bind(&text_digest[..])
        .bind(grants.pool.consent_id().as_uuid())
        .bind(grants.ai.consent_id().as_uuid())
        .execute(tx.conn())
        .await?;
        let unused = match answer {
            Answer::Failed { code, .. } => dispatched.map(|call| AuditEvent::AiFailedAfterCall {
                feature: ai_audit::TALENT_PROFILE_FEATURE,
                failure_code: code,
                provider: None,
                model: None,
                call,
            }),
            Answer::Superseded(_) => dispatched.map(|call| AuditEvent::AiDiscardedSuperseded {
                purpose: Purpose::AiScoring,
                feature: ai_audit::TALENT_PROFILE_FEATURE,
                call,
            }),
            Answer::None | Answer::RateLimited(_) | Answer::Embedded(..) => None,
        };
        if let Some(event) = unused {
            record(&mut tx, unit, candidate, event, now).await?;
        }
        if let Answer::RateLimited(retry_after) = answer
            && input.refused < MAX_REFUSALS - 1
        {
            let delay = rate_retry_delay(*retry_after, input.refused, Uuid::new_v4().as_u128());
            let next = RefreshInput {
                refused: input.refused + 1,
                ..input
            };
            queue::enqueue(tx.conn(), REFRESH_QUEUE, &next, delay).await?;
        }
        if let Answer::Embedded(embeddings, digest) = answer {
            store_embedding(
                &mut tx, unit, candidate, profile, &grants, embeddings, digest,
            )
            .await?;
            ai_audit::append_profile_embedding(&mut tx, &grants.ai, embeddings, digest, now)
                .await
                .map_err(|_| Retry(None))?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The purge of §7.7, bound to grants and not to time: under the candidate's row, deletes the
    /// profile and embedding of grants that are not the active ones. Run twice, it changes
    /// nothing the second time.
    pub async fn purge(&self, input: PurgeTalentInput) -> Result<(), Retry> {
        let organization = OrganizationId::from_uuid(input.organization_id);
        let unit = BusinessUnitId::from_uuid(input.business_unit_id);
        let candidate = CandidateId::from_uuid(input.candidate_id);
        let mut tx = self.begin(organization).await?;
        if repo::candidates::get_for_update(&mut tx, unit, candidate)
            .await?
            .is_none()
        {
            return Ok(());
        }
        let now = self.clock.now();
        let pool = active(&mut tx, unit, candidate, Purpose::TalentPool, now)
            .await?
            .map(|proof| proof.consent_id().as_uuid());
        let ai = active(&mut tx, unit, candidate, Purpose::AiScoring, now)
            .await?
            .map(|proof| proof.consent_id().as_uuid());
        // The embedding goes with its profile.
        let deleted = sqlx::query(&tenant_sql(
            "DELETE FROM talent_profiles
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
               AND (talent_pool_grant_id IS DISTINCT FROM $4
                    OR ai_scoring_grant_id IS DISTINCT FROM $5)",
        ))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(pool)
        .bind(ai)
        .execute(tx.conn())
        .await?
        .rows_affected();
        // A suggestion made under an ended grant goes; an added one stays, without what it says.
        for statement in [
            "DELETE FROM rediscovery_suggestions
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
               AND status <> 'added'
               AND (talent_pool_grant_id IS DISTINCT FROM $4
                    OR ai_scoring_grant_id IS DISTINCT FROM $5)",
            "UPDATE rediscovery_suggestions SET justification = '{}'::jsonb
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
               AND status = 'added' AND justification <> '{}'::jsonb
               AND (talent_pool_grant_id IS DISTINCT FROM $4
                    OR ai_scoring_grant_id IS DISTINCT FROM $5)",
        ] {
            sqlx::query(&tenant_sql(statement))
                .bind(organization.as_uuid())
                .bind(unit.as_uuid())
                .bind(candidate.as_uuid())
                .bind(pool)
                .bind(ai)
                .execute(tx.conn())
                .await?;
        }
        if deleted > 0 && pool.is_some() && ai.is_some() {
            queue::enqueue_refresh(&mut tx, unit, candidate).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Claims the backfill of every organization whose index is older than [`INDEX_VERSION`] and
    /// enqueues its first batch: one backfill per organization and version, however many
    /// processes start at once. Returns how many this call started.
    pub async fn start_backfills(&self) -> Result<usize, Retry> {
        let mut tx = SystemTx::begin(&self.pool).await?;
        let organizations: Vec<Uuid> = sqlx::query_scalar(
            "SELECT o.id FROM organizations o
             LEFT JOIN talent_index_state s ON s.organization_id = o.id
             WHERE coalesce(s.index_version, 0) < $1
             ORDER BY o.id",
        )
        .bind(INDEX_VERSION)
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        let mut started = 0;
        for organization in organizations {
            started += usize::from(
                self.start_backfill(OrganizationId::from_uuid(organization))
                    .await?,
            );
        }
        Ok(started)
    }

    async fn start_backfill(&self, organization: OrganizationId) -> Result<bool, Retry> {
        let mut tx = self.begin(organization).await?;
        let now = self.clock.now().as_microsecond();
        let stale = i64::try_from(BACKFILL_STALE.as_micros()).unwrap_or(i64::MAX);
        let claimed: Option<Option<Uuid>> = sqlx::query_scalar(
            "INSERT INTO talent_index_state AS s (organization_id, claimed_version, claimed_at)
             VALUES ($1, $2, to_timestamp($3::float8 / 1000000))
             ON CONFLICT (organization_id) DO UPDATE
                 SET claimed_version = excluded.claimed_version,
                     claimed_at = excluded.claimed_at,
                     cursor = CASE WHEN s.claimed_version = excluded.claimed_version
                                   THEN s.cursor END
                 WHERE s.index_version < excluded.claimed_version
                   AND (s.claimed_version < excluded.claimed_version
                        OR s.claimed_at < to_timestamp($4::float8 / 1000000))
             RETURNING cursor",
        )
        .bind(organization.as_uuid())
        .bind(INDEX_VERSION)
        .bind(now as f64)
        .bind(now.saturating_sub(stale) as f64)
        .fetch_optional(tx.conn())
        .await?;
        let Some(after) = claimed else {
            return Ok(false);
        };
        let input = BackfillInput {
            organization_id: organization.as_uuid(),
            index_version: INDEX_VERSION,
            after,
        };
        queue::enqueue(tx.conn(), BACKFILL_QUEUE, &input, Duration::ZERO).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// One batch of a backfill: a refresh for each of the next candidates in the pool with a
    /// succeeded parse, then the next batch, or the version on the marker. A batch that is not
    /// the one the marker expects changes nothing. A batch of a newer [`INDEX_VERSION`] than this
    /// process's, met in a rolling deployment, is enqueued again for a process that has it: this
    /// one would build profiles of the old version under the new version's marker.
    pub async fn backfill(&self, input: BackfillInput) -> Result<(), Retry> {
        let organization = OrganizationId::from_uuid(input.organization_id);
        let mut tx = self.begin(organization).await?;
        if input.index_version > INDEX_VERSION {
            queue::enqueue(tx.conn(), BACKFILL_QUEUE, &input, BACKFILL_DELAY).await?;
            tx.commit().await?;
            return Ok(());
        }
        let state = sqlx::query(
            "SELECT index_version, claimed_version, cursor FROM talent_index_state
             WHERE organization_id = $1 FOR UPDATE",
        )
        .bind(organization.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
        let Some(state) = state else {
            return Ok(());
        };
        if state.try_get::<i16, _>("index_version")? >= input.index_version
            || state.try_get::<i16, _>("claimed_version")? != input.index_version
            || state.try_get::<Option<Uuid>, _>("cursor")? != input.after
        {
            return Ok(());
        }
        let now = self.clock.now().as_microsecond() as f64;
        let rows = sqlx::query(&tenant_sql(
            "SELECT c.id, c.business_unit_id FROM candidates c
             WHERE /*tenant*/c.organization_id = $1 AND c.anonymized_at IS NULL
               AND ($2::uuid IS NULL OR c.id > $2)
               AND EXISTS (SELECT 1 FROM resume_parses r
                           WHERE r.organization_id = $1 AND r.business_unit_id = c.business_unit_id
                             AND r.candidate_id = c.id AND r.status = 'succeeded')
               AND (SELECT talvoro_consent_active($1, c.business_unit_id, c.id, p.purpose, p.id,
                               to_timestamp($3::float8 / 1000000))
                    FROM privacy_consents p
                    WHERE p.organization_id = $1 AND p.business_unit_id = c.business_unit_id
                      AND p.candidate_id = c.id AND p.purpose = 'talent_pool'
                    ORDER BY p.occurred_at DESC LIMIT 1)
             ORDER BY c.id
             LIMIT $4",
        ))
        .bind(organization.as_uuid())
        .bind(input.after)
        .bind(now)
        .bind(BACKFILL_BATCH)
        .fetch_all(tx.conn())
        .await?;
        let pace = self.pace(&mut tx).await?;
        let mut last = None;
        let mut spread = Duration::ZERO;
        for row in &rows {
            let candidate: Uuid = row.try_get("id")?;
            let refresh = RefreshInput {
                organization_id: organization.as_uuid(),
                business_unit_id: row.try_get("business_unit_id")?,
                candidate_id: candidate,
                attempt: 0,
                refused: 0,
            };
            queue::enqueue(tx.conn(), REFRESH_QUEUE, &refresh, spread).await?;
            spread += pace.unwrap_or_default();
            last = Some(candidate);
        }
        let more = rows.len() as i64 == BACKFILL_BATCH;
        // `backfilled_at` is when the last refresh is due: the repair waits for it.
        sqlx::query(
            "UPDATE talent_index_state SET claimed_at = to_timestamp($3::float8 / 1000000),
                 cursor = $2,
                 index_version = CASE WHEN $4 THEN index_version ELSE claimed_version END,
                 backfilled_at = CASE WHEN $4 THEN backfilled_at
                                      ELSE to_timestamp($5::float8 / 1000000) END
             WHERE organization_id = $1",
        )
        .bind(organization.as_uuid())
        .bind(last.filter(|_| more))
        .bind(now)
        .bind(more)
        .bind(now + spread.as_micros() as f64)
        .execute(tx.conn())
        .await?;
        if more {
            let next = BackfillInput {
                after: last,
                ..input
            };
            let delay = spread.max(BACKFILL_DELAY);
            queue::enqueue(tx.conn(), BACKFILL_QUEUE, &next, delay).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The daily sweep: one repair for every organization that has profiles, cached query
    /// embeddings, dedicated indexes or claims, and the backfills that are still owed.
    pub async fn sweep(&self) -> Result<(), Retry> {
        let mut tx = SystemTx::begin(&self.pool).await?;
        let organizations: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT organization_id FROM talent_profiles
             UNION SELECT organization_id FROM talent_query_embeddings
             UNION SELECT organization_id FROM talent_hnsw_indexes
             UNION SELECT organization_id FROM talent_refresh_claims
             UNION SELECT organization_id FROM talent_rediscovery_runs WHERE status = 'pending'",
        )
        .fetch_all(tx.conn())
        .await?;
        for organization_id in organizations {
            let input = MaintainInput { organization_id };
            queue::enqueue(tx.conn(), MAINTAIN_QUEUE, &input, Duration::ZERO).await?;
        }
        tx.commit().await?;
        self.start_backfills().await?;
        Ok(())
    }

    /// Registers and retires the organization's dedicated indexes, in a transaction of its own
    /// because it takes the organization's claim lock.
    async fn maintain_indexes(&self, organization: OrganizationId) -> Result<(), Retry> {
        let mut tx = self.begin(organization).await?;
        let configuration = match &self.ai {
            Some(ai) => Some(
                ai.credentials
                    .embedding_configuration(&mut tx)
                    .await
                    .map_err(|_| Retry(None))?,
            ),
            None => None,
        };
        hnsw::maintain(
            &mut tx,
            configuration.as_ref().map(Option::as_ref),
            self.index_policy,
            self.clock.now(),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// One organization's repair: refreshes the profiles of an older [`INDEX_VERSION`] or that
    /// miss an embedding of the current configuration, drops unused query embeddings and expired
    /// claims, purges the profiles whose candidate no longer satisfies the consent predicate, and
    /// keeps the index registry.
    pub async fn maintain(&self, input: MaintainInput) -> Result<(), Retry> {
        let organization = OrganizationId::from_uuid(input.organization_id);
        let now = self.clock.now().as_microsecond();
        let batch = i64::from(self.repair_batch);
        let mut tx = self.begin(organization).await?;

        let configuration = match &self.ai {
            Some(ai) => ai
                .credentials
                .embedding_configuration(&mut tx)
                .await
                .map_err(|_| Retry(None))?,
            None => None,
        };
        // A backfill has the organization's share of the AI calls until its last refresh is due.
        let backfilled: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM talent_index_state
                 WHERE organization_id = $1 AND index_version >= $2
                   AND backfilled_at <= to_timestamp($3::float8 / 1000000))",
        )
        .bind(organization.as_uuid())
        .bind(INDEX_VERSION)
        .bind(now as f64)
        .fetch_one(tx.conn())
        .await?;
        if backfilled {
            let pace = match configuration {
                Some(_) => self.pace(&mut tx).await?.unwrap_or_default(),
                None => Duration::ZERO,
            };
            // No more than the pace starts before the next daily repair.
            let a_day = (24 * 3600 * 1_000_000_u128)
                .checked_div(pace.as_micros())
                .map_or(batch, |fits| {
                    batch.min(i64::try_from(fits).unwrap_or(batch))
                });
            let mut current = Vec::new();
            if let Some(configuration) = &configuration {
                let held = sqlx::query(&tenant_sql(
                    "SELECT DISTINCT config_digest, dimensions FROM talent_profile_embeddings
                     WHERE /*tenant*/organization_id = $1",
                ))
                .bind(organization.as_uuid())
                .fetch_all(tx.conn())
                .await?;
                for row in held {
                    let digest: String = row.try_get("config_digest")?;
                    let dimensions: i32 = row.try_get("dimensions")?;
                    if usize::try_from(dimensions).is_ok_and(|d| configuration.digest(d) == digest)
                    {
                        current.push(digest);
                    }
                }
            }
            let stale = sqlx::query(&tenant_sql(
                "SELECT p.business_unit_id, p.candidate_id FROM talent_profiles p
                 WHERE /*tenant*/p.organization_id = $1
                   AND (p.index_version < $4
                        OR $5 AND NOT EXISTS (SELECT 1 FROM talent_profile_embeddings e
                                   WHERE e.organization_id = $1 AND e.talent_profile_id = p.id
                                     AND e.config_digest = ANY($2)))
                 ORDER BY p.refreshed_at, p.id
                 LIMIT $3",
            ))
            .bind(organization.as_uuid())
            .bind(&current)
            .bind(a_day)
            .bind(INDEX_VERSION)
            .bind(configuration.is_some())
            .fetch_all(tx.conn())
            .await?;
            let mut delay = Duration::ZERO;
            for row in stale {
                let refresh = RefreshInput {
                    organization_id: organization.as_uuid(),
                    business_unit_id: row.try_get("business_unit_id")?,
                    candidate_id: row.try_get("candidate_id")?,
                    attempt: 0,
                    refused: 0,
                };
                queue::enqueue(tx.conn(), REFRESH_QUEUE, &refresh, delay).await?;
                delay += pace;
            }
        }

        let unused = now.saturating_sub(i64::try_from(CACHE_UNUSED.as_micros()).unwrap_or(0));
        loop {
            let deleted = sqlx::query(&tenant_sql(
                "DELETE FROM talent_query_embeddings
                 WHERE /*tenant*/organization_id = $1
                   AND (business_unit_id, config_digest, text_digest) IN (
                       SELECT business_unit_id, config_digest, text_digest
                       FROM talent_query_embeddings
                       WHERE /*tenant*/organization_id = $1
                         AND last_used_at < to_timestamp($2::float8 / 1000000)
                       LIMIT $3)",
            ))
            .bind(organization.as_uuid())
            .bind(unused as f64)
            .bind(CACHE_BATCH)
            .execute(tx.conn())
            .await?
            .rows_affected();
            if deleted < CACHE_BATCH as u64 {
                break;
            }
        }

        let ineligible = sqlx::query(&tenant_sql(
            "SELECT p.business_unit_id, p.candidate_id FROM talent_profiles p
             WHERE /*tenant*/p.organization_id = $1
               AND NOT (talvoro_consent_active($1, p.business_unit_id, p.candidate_id,
                            'talent_pool', p.talent_pool_grant_id,
                            to_timestamp($2::float8 / 1000000))
                        AND talvoro_consent_active($1, p.business_unit_id, p.candidate_id,
                            'ai_scoring', p.ai_scoring_grant_id,
                            to_timestamp($2::float8 / 1000000)))
             ORDER BY p.refreshed_at, p.id
             LIMIT $3",
        ))
        .bind(organization.as_uuid())
        .bind(now as f64)
        .bind(batch)
        .fetch_all(tx.conn())
        .await?;
        // A suggestion outlives its profile, so its grants are checked on their own. An `added`
        // one the purge emptied has nothing left to lose.
        let unsupported = sqlx::query(&tenant_sql(
            "SELECT DISTINCT s.business_unit_id, s.candidate_id FROM rediscovery_suggestions s
             WHERE /*tenant*/s.organization_id = $1
               AND (s.status <> 'added' OR s.justification <> '{}'::jsonb)
               AND NOT (talvoro_consent_active($1, s.business_unit_id, s.candidate_id,
                            'talent_pool', s.talent_pool_grant_id,
                            to_timestamp($2::float8 / 1000000))
                        AND talvoro_consent_active($1, s.business_unit_id, s.candidate_id,
                            'ai_scoring', s.ai_scoring_grant_id,
                            to_timestamp($2::float8 / 1000000)))
             LIMIT $3",
        ))
        .bind(organization.as_uuid())
        .bind(now as f64)
        .bind(batch)
        .fetch_all(tx.conn())
        .await?;
        for row in ineligible.into_iter().chain(unsupported) {
            queue::enqueue_purge(
                &mut tx,
                BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
                CandidateId::from_uuid(row.try_get("candidate_id")?),
            )
            .await?;
        }
        requeue_stuck_runs(&mut tx, now, batch).await?;
        // A claim that expired is of a refresh whose worker died. Last, so that a commit that
        // still names one waits for the shortest time.
        sqlx::query(&tenant_sql(
            "DELETE FROM talent_refresh_claims
             WHERE /*tenant*/organization_id = $1
               AND claimed_until <= to_timestamp($2::float8 / 1000000)",
        ))
        .bind(organization.as_uuid())
        .bind(now as f64)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        self.maintain_indexes(organization).await?;
        Ok(())
    }
}

/// Queues again each run that is still `pending` after an hour with no live task: its task used
/// its last retry. The claim step decides whether the new task may run.
async fn requeue_stuck_runs(tx: &mut TenantTx, now: i64, batch: i64) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    let stuck: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(
        "SELECT r.id FROM talent_rediscovery_runs r
         WHERE /*tenant*/r.organization_id = $1 AND r.status = 'pending'
           AND r.created_at < to_timestamp($3::float8 / 1000000) - interval '1 hour'
           AND NOT EXISTS (SELECT 1 FROM underway.task t
               WHERE t.task_queue_name = $2 AND t.state IN ('pending', 'in_progress')
                 AND t.input -> 'step_input' ->> 'run_id' = r.id::text)
         ORDER BY r.created_at, r.id
         LIMIT $4",
    ))
    .bind(organization)
    .bind(REDISCOVERY_QUEUE)
    .bind(now as f64)
    .bind(batch)
    .fetch_all(tx.conn())
    .await?;
    for run_id in stuck {
        let input = RediscoveryInput {
            organization_id: organization,
            run_id,
        };
        queue::enqueue(tx.conn(), REDISCOVERY_QUEUE, &input, Duration::ZERO).await?;
        tracing::warn!(
            metric = "talent_rediscovery_run_requeued",
            %run_id,
            organization_id = %organization,
            "a pending rediscovery run had no task and was queued again"
        );
    }
    Ok(())
}

/// What a refresh's provider call gave.
enum Answer {
    /// No call was made, or nothing left for the provider.
    None,
    /// The call gave no embedding. `sent` is empty all the same when the first request's usage
    /// record could not be written.
    Failed {
        code: &'static str,
        sent: Vec<Uuid>,
        dispatched: bool,
    },
    /// The rate limit refused the call before anything was sent.
    RateLimited(Duration),
    /// The account changed between two attempts.
    Superseded(Vec<Uuid>),
    Embedded(Box<CandidateEmbeddings>, [u8; 32]),
}

impl Answer {
    /// A call that failed after it was sent.
    fn failed(sent: Vec<Uuid>) -> Self {
        Self::Failed {
            code: "provider_error",
            sent,
            dispatched: true,
        }
    }

    fn sent(&self) -> &[Uuid] {
        match self {
            Self::None | Self::RateLimited(_) => &[],
            Self::Failed { sent, .. } | Self::Superseded(sent) => sent,
            Self::Embedded(embeddings, _) => &embeddings.sent,
        }
    }

    fn dispatched(&self) -> bool {
        match self {
            Self::None | Self::RateLimited(_) => false,
            Self::Failed { dispatched, .. } => *dispatched,
            Self::Superseded(sent) => !sent.is_empty(),
            Self::Embedded(..) => true,
        }
    }
}

/// The key of one provider call: the claim it was made under.
fn call_key(claim: Uuid) -> String {
    format!("{EMBED_PURPOSE}:{claim}")
}

/// Takes the outcome of one call; `false` when it has one already.
async fn claim_call(
    tx: &mut TenantTx,
    parse: Uuid,
    key: &str,
    now: Timestamp,
) -> Result<bool, DbError> {
    let inserted = sqlx::query(
        "INSERT INTO ai_call_finalizations (organization_id, subject_kind, subject_id,
             call_attempt_key, created_at)
         VALUES ($1, 'resume_parse', $2, $3, to_timestamp($4::float8 / 1000000))
         ON CONFLICT DO NOTHING",
    )
    .bind(tx.organization_id().as_uuid())
    .bind(parse)
    .bind(key)
    .bind(now.as_microsecond() as f64)
    .execute(tx.conn())
    .await?;
    Ok(inserted.rows_affected() == 1)
}

/// Says that the profile was looked at now and is as it should be.
async fn touch_profile(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "UPDATE talent_profiles SET refreshed_at = to_timestamp($4::float8 / 1000000)
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(now.as_microsecond() as f64)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Removes a candidate's profile; its embedding goes with it.
async fn delete_profile(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "DELETE FROM talent_profiles
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .execute(tx.conn())
    .await?;
    Ok(())
}

async fn record(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    event: AuditEvent,
    now: Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::System,
            subject: Subject::Candidate(candidate),
            event,
            trace_id: None,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

async fn release_in(tx: &mut TenantTx, claim: Uuid) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(
        "DELETE FROM talent_refresh_claims
         WHERE /*tenant*/organization_id = $1 AND claim_id = $2",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(claim)
    .execute(tx.conn())
    .await?;
    Ok(())
}

async fn stored_profile(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Option<StoredProfile>, DbError> {
    let row = sqlx::query(&tenant_sql(
        "SELECT p.built_from_digest, p.talent_pool_grant_id, p.ai_scoring_grant_id,
             e.text_digest, e.config_digest, e.dimensions,
             e.talent_pool_grant_id AS embedded_pool, e.ai_scoring_grant_id AS embedded_ai
         FROM talent_profiles p
         LEFT JOIN talent_profile_embeddings e
           ON e.organization_id = $1 AND e.talent_profile_id = p.id
         WHERE /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2
           AND p.candidate_id = $3
         LIMIT 1",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .fetch_optional(tx.conn())
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let embedding = match row.try_get::<Option<Vec<u8>>, _>("text_digest")? {
        Some(text_digest) => Some(StoredEmbedding {
            text_digest,
            config_digest: row.try_get("config_digest")?,
            dimensions: row.try_get("dimensions")?,
            grants: (row.try_get("embedded_pool")?, row.try_get("embedded_ai")?),
        }),
        None => None,
    };
    Ok(Some(StoredProfile {
        digest: row.try_get("built_from_digest")?,
        grants: (
            row.try_get("talent_pool_grant_id")?,
            row.try_get("ai_scoring_grant_id")?,
        ),
        embedding,
    }))
}

async fn upsert_profile(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    grants: &Grants,
    sources: &Sources,
    now: Timestamp,
) -> Result<Uuid, DbError> {
    Ok(sqlx::query_scalar(
        "INSERT INTO talent_profiles (id, organization_id, business_unit_id, candidate_id,
             resume_parse_id, ai_scoring_grant_id, talent_pool_grant_id, text_config,
             search_document, skill_keys, experience_months, country_code, latitude, longitude,
             location_source, index_version, built_from_digest, refreshed_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8,
             setweight(to_tsvector($8::regconfig, $9), 'A')
                 || setweight(to_tsvector($8::regconfig, $10), 'B')
                 || setweight(to_tsvector($8::regconfig, $11), 'C')
                 || setweight(to_tsvector($8::regconfig, $12), 'D'),
             $13, $14, $15, $16, $17, $18, $19, $20, to_timestamp($21::float8 / 1000000))
         ON CONFLICT (organization_id, business_unit_id, candidate_id) DO UPDATE SET
             resume_parse_id = excluded.resume_parse_id,
             ai_scoring_grant_id = excluded.ai_scoring_grant_id,
             talent_pool_grant_id = excluded.talent_pool_grant_id,
             text_config = excluded.text_config, search_document = excluded.search_document,
             skill_keys = excluded.skill_keys, experience_months = excluded.experience_months,
             country_code = excluded.country_code, latitude = excluded.latitude,
             longitude = excluded.longitude, location_source = excluded.location_source,
             index_version = excluded.index_version,
             built_from_digest = excluded.built_from_digest, refreshed_at = excluded.refreshed_at
         RETURNING id",
    )
    .bind(Uuid::new_v4())
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(sources.parse)
    .bind(grants.ai.consent_id().as_uuid())
    .bind(grants.pool.consent_id().as_uuid())
    .bind(sources.text_config.as_str())
    .bind(&sources.inputs.skills)
    .bind(&sources.inputs.titles)
    .bind(&sources.inputs.employers)
    .bind(&sources.inputs.source_text)
    .bind(&sources.inputs.skill_keys)
    .bind(sources.experience_months)
    .bind(&sources.location.country)
    .bind(sources.location.latitude)
    .bind(sources.location.longitude)
    .bind(sources.location.source.map(LocationSource::as_str))
    .bind(INDEX_VERSION)
    .bind(&sources.digest[..])
    .bind(now.as_microsecond() as f64)
    .fetch_one(tx.conn())
    .await?)
}

async fn store_embedding(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    profile: Uuid,
    grants: &Grants,
    answer: &CandidateEmbeddings,
    text_digest: &[u8; 32],
) -> Result<(), DbError> {
    let embeddings = &answer.embeddings;
    let vector = embeddings
        .vectors
        .first()
        .ok_or_else(|| DbError::Query("a provider answered no vector".into()))?;
    let vector = serde_json::to_string(vector)
        .map_err(|_| DbError::Query("a vector does not serialize".into()))?;
    // One embedding per profile: another model's row is of an old configuration.
    sqlx::query(&tenant_sql(
        "DELETE FROM talent_profile_embeddings
         WHERE /*tenant*/organization_id = $1 AND talent_profile_id = $2",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(profile)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO talent_profile_embeddings (organization_id, business_unit_id, candidate_id,
             talent_profile_id, text_digest, model, dimensions, config_digest, embedding,
             ai_scoring_grant_id, talent_pool_grant_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::vector, $10, $11)",
    )
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(profile)
    .bind(&text_digest[..])
    .bind(&embeddings.model)
    .bind(i32::try_from(embeddings.dimensions).unwrap_or(i32::MAX))
    .bind(&embeddings.config_digest)
    .bind(vector)
    .bind(grants.ai.consent_id().as_uuid())
    .bind(grants.pool.consent_id().as_uuid())
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// The text of a profile's embedding, as the audit payload names it.
pub(crate) fn text_digest_hex(digest: &[u8; 32]) -> String {
    hex(digest)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn the_random_part_of_a_refused_refresh_doubles_up_to_one_hour() {
        let windows: Vec<u64> = [0, 1, 2, 5, 6, u8::MAX]
            .map(|refused| rate_retry_window(refused).as_secs())
            .to_vec();
        assert_eq!(windows, [60, 120, 240, 1920, 3600, 3600]);
    }

    proptest! {
        #[test]
        fn a_refused_refresh_waits_from_retry_after_to_at_most_its_window(
            retry_after in 0..86_400_u64,
            refused in any::<u8>(),
            random in any::<u128>(),
        ) {
            let retry_after = Duration::from_secs(retry_after);
            let delay = rate_retry_delay(retry_after, refused, random);
            prop_assert!(delay >= retry_after);
            prop_assert!(delay < retry_after + rate_retry_window(refused));
            prop_assert!(delay <= retry_after + Duration::from_secs(3600));
        }
    }
}
