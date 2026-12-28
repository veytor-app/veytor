//! One run: claim, validate, embed, rank and the guarded commit, each in a short transaction,
//! none of them open while the provider answers.

use std::collections::HashSet;
use std::pin::pin;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::country_packs::CountryCode;
use crate::db::DbError;
use crate::geo::LatLon;
use crate::ids::{
    BusinessUnitId, CandidateId, JobId, OrganizationId, RediscoverySuggestionId,
    TalentRediscoveryRunId,
};
use crate::jobs::JobStatus;
use crate::privacy::ai_audit::{
    self, AppendError, ComputedEntry, TalentSearchKind, TalentSearchWeights, Weights,
};
use crate::privacy::guard::ConsentProof;
use crate::repo::{self, tenant_sql};
use crate::tenancy::TenantTx;

use super::super::audit_budget;
use super::super::jobs::{Retry, TalentJobs};
use super::super::page::{Described, Hit, hits, in_pool};
use super::super::query_embedding::{QueryEmbedding, QueryEmbeddings, QueryRequest};
use super::super::queue::{self, REDISCOVERY_QUEUE, RediscoveryInput};
use super::super::search::{
    self, Filters, PayCeiling, QueryVector, RRF_K, RankedCandidate, SearchQuery,
};
use super::{JobQuery, REDISCOVERY_LIMIT, audit_completed, job_query, periods_per_year, radius_km};

/// How long a claim lasts without a renewal.
const LEASE: &str = "120 seconds";
/// How long a budget reservation admits a guarded commit.
const RESERVATION_TTL: &str = "30 seconds";
/// The delay before a run that found its organization claimed tries again.
const BUSY_DELAY: Duration = Duration::from_secs(5);

/// The claimed run.
struct Claim {
    organization: OrganizationId,
    unit: BusinessUnitId,
    job: JobId,
    run: Uuid,
    owner: Uuid,
}

/// The stored run, as its row lock reads it.
struct RunRow {
    pending: bool,
    criteria_digest: Vec<u8>,
    query_digest: Vec<u8>,
}

/// Why a run ends without suggestions.
#[derive(Clone, Copy)]
enum Skip {
    JobNotOpen,
    JobChanged,
}

/// The job's query as validated, with what locating its postal code gave.
struct Validated {
    query: JobQuery,
    digest: [u8; 32],
    centre: Option<(LatLon, f64)>,
}

fn append_error(error: AppendError) -> Retry {
    tracing::warn!(%error, "a rediscovery run could not write its audit rows");
    Retry(None)
}

impl TalentJobs {
    /// Runs one rediscovery run (spec §6.6 steps 4 to 6). A run that is not pending does
    /// nothing.
    pub async fn rediscover(&self, input: RediscoveryInput) -> Result<(), Retry> {
        let done = self.attempt(input).await;
        // The queue keeps no database error, so this is the one line a failed attempt leaves.
        if let Err(Retry(Some(sqlstate))) = &done {
            tracing::warn!(
                run_id = %input.run_id,
                %sqlstate,
                "a rediscovery run failed on the database"
            );
        }
        done
    }

    async fn attempt(&self, input: RediscoveryInput) -> Result<(), Retry> {
        let Some(claim) = self.claim_run(input).await? else {
            return Ok(());
        };
        let done = self.claimed(&claim).await;
        if done.is_err() {
            // The next attempt is admitted at once, not after the lease ends.
            let mut tx = self.begin(claim.organization).await?;
            release(&mut tx, &claim).await?;
            tx.commit().await?;
        }
        done
    }

    /// Takes the organization's claim and the run's share of the audit budget together.
    async fn claim_run(&self, input: RediscoveryInput) -> Result<Option<Claim>, Retry> {
        let organization = OrganizationId::from_uuid(input.organization_id);
        let mut tx = self.begin(organization).await?;
        let found: Option<(Uuid, Uuid)> = sqlx::query_as(&tenant_sql(
            "SELECT business_unit_id, job_id FROM talent_rediscovery_runs
             WHERE /*tenant*/organization_id = $1 AND id = $2 AND status = 'pending'",
        ))
        .bind(organization.as_uuid())
        .bind(input.run_id)
        .fetch_optional(tx.conn())
        .await?;
        let Some((unit, job)) = found else {
            return Ok(None);
        };
        let claim = Claim {
            organization,
            unit: BusinessUnitId::from_uuid(unit),
            job: JobId::from_uuid(job),
            run: input.run_id,
            owner: Uuid::new_v4(),
        };
        let claimed = sqlx::query(
            "INSERT INTO talent_rediscovery_leases AS l (organization_id, run_id, owner,
                 expires_at)
             VALUES ($1, $2, $3, clock_timestamp() + $4::interval)
             ON CONFLICT (organization_id) DO UPDATE
                 SET run_id = EXCLUDED.run_id, owner = EXCLUDED.owner,
                     expires_at = EXCLUDED.expires_at
                 WHERE l.expires_at < clock_timestamp()",
        )
        .bind(organization.as_uuid())
        .bind(claim.run)
        .bind(claim.owner)
        .bind(LEASE)
        .execute(tx.conn())
        .await?
        .rows_affected();
        if claimed == 0 {
            queue::enqueue(tx.conn(), REDISCOVERY_QUEUE, &input, BUSY_DELAY).await?;
            tx.commit().await?;
            return Ok(None);
        }
        if let Err(wait) = self.reserve(&mut tx, &claim).await? {
            // Neither the claim nor half a reservation stays.
            drop(tx);
            self.defer(organization, input, wait).await?;
            return Ok(None);
        }
        tx.commit().await?;
        Ok(Some(claim))
    }

    async fn reserve(
        &self,
        tx: &mut TenantTx,
        claim: &Claim,
    ) -> Result<Result<(), Duration>, Retry> {
        let taken = audit_budget::reserve_on(
            tx.conn(),
            claim.organization,
            REDISCOVERY_LIMIT,
            self.audit_entries_per_minute,
            self.clock.now(),
        )
        .await?;
        if taken.is_ok() {
            sqlx::query(&tenant_sql(
                "UPDATE talent_rediscovery_runs SET budget_reserved_at = clock_timestamp()
                 WHERE /*tenant*/organization_id = $1 AND id = $2",
            ))
            .bind(claim.organization.as_uuid())
            .bind(claim.run)
            .execute(tx.conn())
            .await?;
        }
        Ok(taken)
    }

    async fn defer(
        &self,
        organization: OrganizationId,
        input: RediscoveryInput,
        delay: Duration,
    ) -> Result<(), Retry> {
        tracing::info!(
            metric = "talent_rediscovery_deferred_total",
            "a rediscovery run waits for its organization's audit budget"
        );
        let mut tx = self.begin(organization).await?;
        queue::enqueue(tx.conn(), REDISCOVERY_QUEUE, &input, delay).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The transaction of a claimed step, whose first statement renews the claim. `None` when
    /// the claim expired or was taken: the run goes back to the claim step.
    async fn renewed(&self, claim: &Claim) -> Result<Option<TenantTx>, Retry> {
        let mut tx = self.begin(claim.organization).await?;
        if renew_lease(tx.conn(), claim.organization, claim.owner).await? {
            return Ok(Some(tx));
        }
        drop(tx);
        let input = RediscoveryInput {
            organization_id: claim.organization.as_uuid(),
            run_id: claim.run,
        };
        self.defer(claim.organization, input, BUSY_DELAY).await?;
        Ok(None)
    }

    /// Waits for `call`, renewing the claim while it is pending, so that a slow provider does
    /// not lose it. `None` when the claim was lost: the run is queued again, and the call still
    /// ends, so that its usage is recorded.
    async fn keeping_claim<T>(
        &self,
        claim: &Claim,
        call: impl Future<Output = T>,
    ) -> Result<Option<T>, Retry> {
        let mut call = pin!(call);
        let lost = async {
            let mut ticks = tokio::time::interval(self.lease_renewal);
            // The first tick is immediate.
            ticks.tick().await;
            loop {
                ticks.tick().await;
                let Some(tx) = self.renewed(claim).await? else {
                    return Ok::<(), Retry>(());
                };
                tx.commit().await?;
            }
        };
        tokio::select! {
            done = &mut call => Ok(Some(done)),
            lost = lost => {
                call.await;
                lost.map(|()| None)
            }
        }
    }

    async fn claimed(&self, claim: &Claim) -> Result<(), Retry> {
        let Some(validated) = self.validate(claim).await? else {
            return Ok(());
        };
        let embedding = match validated.query.semantic_text.as_str() {
            "" => None,
            text => {
                let embeddings = QueryEmbeddings {
                    pool: self.pool.clone(),
                    ai: self.ai.clone(),
                    lock_timeout: self.lock_timeout,
                };
                let call = embeddings.embed(QueryRequest {
                    organization_id: claim.organization,
                    business_unit_id: claim.unit,
                    text,
                    request_id: claim.run.to_string(),
                    now: self.clock.now(),
                });
                let Some(embedded) = self.keeping_claim(claim, call).await? else {
                    return Ok(());
                };
                embedded?
            }
        };
        let Some(ranked) = self.rank(claim, &validated, embedding.as_ref()).await? else {
            return Ok(());
        };
        if !self.readmit(claim).await? {
            return Ok(());
        }
        self.commit_run(claim, &validated, embedding.as_ref(), &ranked)
            .await
    }

    /// Step 4: only the query read under the job's lock is embedded and ranked, so the text of
    /// a later draft never reaches the provider.
    async fn validate(&self, claim: &Claim) -> Result<Option<Validated>, Retry> {
        let Some(mut tx) = self.renewed(claim).await? else {
            return Ok(None);
        };
        let job = repo::jobs::get_for_share(&mut tx, claim.unit, claim.job)
            .await?
            .ok_or(Retry(None))?;
        let run = lock_run(&mut tx, claim).await?;
        if !run.pending {
            release(&mut tx, claim).await?;
            tx.commit().await?;
            return Ok(None);
        }
        let query = job_query(&mut tx, claim.unit, &job).await?;
        let digest = query.digest();
        let skip = if job.status != JobStatus::Open {
            Some(Skip::JobNotOpen)
        } else if run.criteria_digest != query.criteria_digest || run.query_digest != digest {
            Some(Skip::JobChanged)
        } else {
            None
        };
        if let Some(skip) = skip {
            self.skip(&mut tx, claim, skip).await?;
            tx.commit().await?;
            return Ok(None);
        }
        tx.commit().await?;
        let centre = query.filter.location.as_ref().and_then(|location| {
            let country = CountryCode::parse(&location.country_code)?;
            let centre = self
                .geocoder
                .locate(country, location.postal_code.as_deref()?)?;
            Some((centre, radius_km(location.radius?, query.distance_unit)))
        });
        Ok(Some(Validated {
            query,
            digest,
            centre,
        }))
    }

    async fn rank(
        &self,
        claim: &Claim,
        validated: &Validated,
        embedding: Option<&QueryEmbedding>,
    ) -> Result<Option<Vec<RankedCandidate>>, Retry> {
        let Some(mut tx) = self.renewed(claim).await? else {
            return Ok(None);
        };
        sqlx::query(
            "SELECT set_config('statement_timeout', $1, true),
                    set_config('plan_cache_mode', 'force_custom_plan', true)",
        )
        .bind(self.statement_timeout.as_millis().to_string())
        .execute(tx.conn())
        .await?;
        let filter = &validated.query.filter;
        let pay = filter.compensation.as_ref().and_then(|pay| {
            Some(PayCeiling {
                max_cents: pay.max_cents,
                currency: &pay.currency,
                periods_per_year: periods_per_year(&pay.period)?,
            })
        });
        let text = validated.query.text_query.as_str();
        let ranked = search::ranked(
            &mut tx,
            &SearchQuery {
                business_unit_id: claim.unit,
                now: self.clock.now(),
                filters: Filters {
                    skill_keys: &[],
                    min_years: filter
                        .experience
                        .and_then(|e| i32::try_from(e.min_years).ok()),
                    max_years: None,
                    // A radius replaces the country test (spec §6.3).
                    country_code: filter
                        .location
                        .as_ref()
                        .filter(|_| validated.centre.is_none())
                        .map(|location| location.country_code.as_str()),
                    within: validated.centre,
                    pay,
                    contract_types: &filter.contract_types,
                    without_job: Some(claim.job),
                },
                text: (!text.is_empty()).then_some(text),
                vector: embedding.map(|e| QueryVector {
                    values: &e.values,
                    config_digest: &e.config_digest,
                }),
                after: None,
                rows: REDISCOVERY_LIMIT,
                exact_only: false,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(Some(ranked.candidates))
    }

    /// Takes the budget again when the reservation is too old to admit the commit, before any
    /// candidate is locked.
    async fn readmit(&self, claim: &Claim) -> Result<bool, Retry> {
        let Some(mut tx) = self.renewed(claim).await? else {
            return Ok(false);
        };
        let fresh: bool = sqlx::query_scalar(&tenant_sql(
            "SELECT coalesce(budget_reserved_at >= clock_timestamp() - $3::interval, false)
             FROM talent_rediscovery_runs
             WHERE /*tenant*/organization_id = $1 AND id = $2",
        ))
        .bind(claim.organization.as_uuid())
        .bind(claim.run)
        .bind(RESERVATION_TTL)
        .fetch_one(tx.conn())
        .await?;
        if fresh {
            tx.commit().await?;
            return Ok(true);
        }
        if let Err(wait) = self.reserve(&mut tx, claim).await? {
            drop(tx);
            let mut tx = self.begin(claim.organization).await?;
            release(&mut tx, claim).await?;
            tx.commit().await?;
            let input = RediscoveryInput {
                organization_id: claim.organization.as_uuid(),
                run_id: claim.run,
            };
            self.defer(claim.organization, input, wait).await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    async fn skip(&self, tx: &mut TenantTx, claim: &Claim, skip: Skip) -> Result<(), Retry> {
        let code = match skip {
            Skip::JobNotOpen => "job_not_open",
            Skip::JobChanged => "job_changed",
        };
        let now = self.clock.now();
        sqlx::query(&tenant_sql(
            "UPDATE talent_rediscovery_runs
             SET status = 'skipped', failure_code = $3, completed_at = $4::text::timestamptz
             WHERE /*tenant*/organization_id = $1 AND id = $2 AND status = 'pending'",
        ))
        .bind(claim.organization.as_uuid())
        .bind(claim.run)
        .bind(code)
        .bind(now.to_string())
        .execute(tx.conn())
        .await?;
        let run = TalentRediscoveryRunId::from_uuid(claim.run);
        audit_completed(tx, claim.unit, claim.job, run, "skipped", None, now).await?;
        release(tx, claim).await?;
        Ok(())
    }

    /// Step 5: the lock order is the claim, the candidates, the job, the run, and the AI audit
    /// chain head last.
    async fn commit_run(
        &self,
        claim: &Claim,
        validated: &Validated,
        embedding: Option<&QueryEmbedding>,
        ranked: &[RankedCandidate],
    ) -> Result<(), Retry> {
        let Some(mut tx) = self.renewed(claim).await? else {
            return Ok(());
        };
        let now = self.clock.now();
        let built: Vec<(CandidateId, [Uuid; 2])> = ranked
            .iter()
            .map(|row| {
                let grants = [row.talent_pool_grant_id, row.ai_scoring_grant_id];
                (row.key.candidate_id, grants)
            })
            .collect();
        // Locks the candidates in ID order. One whose grants are no longer those the ranking
        // read is left out.
        let proofs = in_pool(&mut tx, claim.unit, &built, now).await?;
        let job = repo::jobs::get_for_share(&mut tx, claim.unit, claim.job)
            .await?
            .ok_or(Retry(None))?;
        let run = lock_run(&mut tx, claim).await?;
        if !run.pending {
            release(&mut tx, claim).await?;
            tx.commit().await?;
            return Ok(());
        }
        if job.status != JobStatus::Open {
            self.skip(&mut tx, claim, Skip::JobNotOpen).await?;
            tx.commit().await?;
            return Ok(());
        }
        let current = job_query(&mut tx, claim.unit, &job).await?;
        if run.criteria_digest != current.criteria_digest
            || validated.digest != current.digest()
            || !is_latest(&mut tx, claim).await?
        {
            self.skip(&mut tx, claim, Skip::JobChanged).await?;
            tx.commit().await?;
            return Ok(());
        }

        let ids: Vec<Uuid> = proofs.keys().map(|id| id.as_uuid()).collect();
        let decided = decided(&mut tx, claim, &ids).await?;
        let kept: Vec<RankedCandidate> = ranked
            .iter()
            .filter(|row| {
                let id = row.key.candidate_id;
                proofs.contains_key(&id) && !decided.contains(&id.as_uuid())
            })
            .cloned()
            .collect();
        let described = Described {
            unit: claim.unit,
            chips: &validated.query.criteria,
            centre: validated.centre,
            fused: !validated.query.text_query.is_empty() || embedding.is_some(),
        };
        let mut found = hits(&mut tx, &described, &kept).await?.ok_or(Retry(None))?;
        for (rank, hit) in (1..).zip(&mut found) {
            hit.rank = rank;
        }

        sqlx::query(&tenant_sql(
            "UPDATE rediscovery_suggestions SET status = 'superseded'
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
               AND status = 'suggested'",
        ))
        .bind(claim.organization.as_uuid())
        .bind(claim.unit.as_uuid())
        .bind(claim.job.as_uuid())
        .execute(tx.conn())
        .await?;
        let semantic = match embedding {
            Some(_) => "used",
            None => "unavailable",
        };
        let run_id = TalentRediscoveryRunId::from_uuid(claim.run);
        audit_completed(
            &mut tx,
            claim.unit,
            claim.job,
            run_id,
            "succeeded",
            Some(semantic),
            now,
        )
        .await?;
        let entries = append_entries(&mut tx, validated, embedding, &found, &proofs, now).await?;
        for ((hit, row), entry) in found.iter().zip(&kept).zip(entries) {
            insert_suggestion(&mut tx, claim, validated, hit, row, entry, now).await?;
        }
        let filter = serde_json::to_string(&validated.query.filter).map_err(|_| Retry(None))?;
        let committed = sqlx::query(&tenant_sql(
            "UPDATE talent_rediscovery_runs
             SET status = 'succeeded', semantic = $3, filter = $4::jsonb,
                 completed_at = $5::text::timestamptz
             WHERE /*tenant*/organization_id = $1 AND id = $2 AND status = 'pending'
               AND budget_reserved_at >= clock_timestamp() - $6::interval",
        ))
        .bind(claim.organization.as_uuid())
        .bind(claim.run)
        .bind(semantic)
        .bind(filter)
        .bind(now.to_string())
        .bind(RESERVATION_TTL)
        .execute(tx.conn())
        .await?
        .rows_affected();
        if committed == 0 {
            return Err(Retry(None));
        }
        release(&mut tx, claim).await?;
        tx.commit().await?;
        Ok(())
    }
}

/// Extends the organization's claim, only while `owner` still holds it unexpired.
pub async fn renew_lease(
    conn: &mut PgConnection,
    organization: OrganizationId,
    owner: Uuid,
) -> Result<bool, DbError> {
    let renewed = sqlx::query(
        "UPDATE talent_rediscovery_leases
         SET expires_at = clock_timestamp() + $3::interval
         WHERE organization_id = $1 AND owner = $2 AND expires_at >= clock_timestamp()",
    )
    .bind(organization.as_uuid())
    .bind(owner)
    .bind(LEASE)
    .execute(conn)
    .await?;
    Ok(renewed.rows_affected() == 1)
}

/// Deletes the claim, only while it is still this attempt's.
async fn release(tx: &mut TenantTx, claim: &Claim) -> Result<(), DbError> {
    sqlx::query("DELETE FROM talent_rediscovery_leases WHERE organization_id = $1 AND owner = $2")
        .bind(claim.organization.as_uuid())
        .bind(claim.owner)
        .execute(tx.conn())
        .await?;
    Ok(())
}

async fn lock_run(tx: &mut TenantTx, claim: &Claim) -> Result<RunRow, DbError> {
    let row = sqlx::query(&tenant_sql(
        "SELECT status, criteria_digest, query_digest FROM talent_rediscovery_runs
         WHERE /*tenant*/organization_id = $1 AND id = $2
         FOR UPDATE",
    ))
    .bind(claim.organization.as_uuid())
    .bind(claim.run)
    .fetch_one(tx.conn())
    .await?;
    Ok(RunRow {
        pending: row.try_get::<&str, _>("status")? == "pending",
        criteria_digest: row.try_get("criteria_digest")?,
        query_digest: row.try_get("query_digest")?,
    })
}

async fn is_latest(tx: &mut TenantTx, claim: &Claim) -> Result<bool, DbError> {
    let latest: Uuid = sqlx::query_scalar(&tenant_sql(
        "SELECT id FROM talent_rediscovery_runs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    ))
    .bind(claim.organization.as_uuid())
    .bind(claim.unit.as_uuid())
    .bind(claim.job.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    Ok(latest == claim.run)
}

/// Who of `candidates` applied to the job or was decided on for it meanwhile. Their rows are
/// locked, and an add or a dismissal holds that lock until it commits.
async fn decided(
    tx: &mut TenantTx,
    claim: &Claim,
    candidates: &[Uuid],
) -> Result<HashSet<Uuid>, DbError> {
    let found: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(
        "SELECT candidate_id FROM applications
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
           AND candidate_id = ANY($4)
         UNION
         SELECT candidate_id FROM rediscovery_suggestions
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
           AND candidate_id = ANY($4) AND status IN ('added', 'dismissed')",
    ))
    .bind(claim.organization.as_uuid())
    .bind(claim.unit.as_uuid())
    .bind(claim.job.as_uuid())
    .bind(candidates)
    .fetch_all(tx.conn())
    .await?;
    Ok(found.into_iter().collect())
}

/// One AI audit row per suggestion. The chained row holds only what every suggestion of the run
/// shares; the ranks and the justification go to the erasable payload.
async fn append_entries(
    tx: &mut TenantTx,
    validated: &Validated,
    embedding: Option<&QueryEmbedding>,
    found: &[Hit],
    proofs: &std::collections::HashMap<CandidateId, ConsentProof>,
    now: Timestamp,
) -> Result<Vec<crate::ids::AiAuditEntryId>, Retry> {
    let query = &validated.query;
    let weights = Weights {
        talent_search: Some(TalentSearchWeights {
            kind: Some(TalentSearchKind::Rediscovery),
            rrf_k: u32::try_from(RRF_K).ok(),
            filter: Some(query.filter.clone()),
        }),
        ..Weights::default()
    };
    let outcomes: Vec<Value> = found
        .iter()
        .map(|hit| {
            let mut justification = hit.justification.clone();
            // A distance would come from the job's postal code, which the candidate's export,
            // a copy of this payload, never shows.
            justification.distance_km = None;
            let mut outcome = json!({
                "rank": hit.rank,
                "rrf": hit.rrf,
                "justification": justification.for_audit(query.distance_unit),
            });
            if let Some(embedding) = embedding {
                outcome["query_embedding"] = json!({
                    "provider": embedding.provider.as_str(),
                    "model": embedding.model,
                    "input_tokens": embedding.input_tokens,
                });
            }
            outcome
        })
        .collect();
    let inputs = [("search", query.semantic_text.as_str())];
    let entries: Vec<(&ConsentProof, ComputedEntry<'_>)> = found
        .iter()
        .zip(&outcomes)
        .filter_map(|(hit, outcome)| {
            let entry = ComputedEntry {
                feature: "talent.rediscovery",
                llm_purpose: "talent.rank",
                embedding: embedding.map(|e| (e.provider, e.model.as_str())),
                prompt_version: "talent-v1",
                weights: &weights,
                inputs: &inputs,
                outcome,
            };
            proofs.get(&hit.candidate_id).map(|proof| (proof, entry))
        })
        .collect();
    ai_audit::append_computed_many(tx, &entries, now)
        .await
        .map_err(append_error)
}

async fn insert_suggestion(
    tx: &mut TenantTx,
    claim: &Claim,
    validated: &Validated,
    hit: &Hit,
    row: &RankedCandidate,
    entry: crate::ids::AiAuditEntryId,
    now: Timestamp,
) -> Result<(), Retry> {
    let justification =
        serde_json::to_string(&hit.justification.stored(validated.query.distance_unit))
            .map_err(|_| Retry(None))?;
    sqlx::query(
        "INSERT INTO rediscovery_suggestions (id, organization_id, business_unit_id, job_id,
             candidate_id, run_id, rank, justification, ai_scoring_grant_id,
             talent_pool_grant_id, ai_audit_entry_id, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8::jsonb, $9, $10, $11, $12::text::timestamptz)",
    )
    .bind(RediscoverySuggestionId::new().as_uuid())
    .bind(claim.organization.as_uuid())
    .bind(claim.unit.as_uuid())
    .bind(claim.job.as_uuid())
    .bind(hit.candidate_id.as_uuid())
    .bind(claim.run)
    .bind(i32::try_from(hit.rank).map_err(|_| Retry(None))?)
    .bind(justification)
    .bind(row.ai_scoring_grant_id)
    .bind(row.talent_pool_grant_id)
    .bind(entry.as_uuid())
    .bind(now.to_string())
    .execute(tx.conn())
    .await
    .map_err(DbError::from)?;
    Ok(())
}
