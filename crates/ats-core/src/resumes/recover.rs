//! The daily `resumes.recover` (resume matching spec §7.11, Recovery sweep): a purge that used
//! up its attempts is queued again, an eligible document without a parse gets one, and a
//! `pending` parse with no unfinished job gets a new one. It calls no provider, and a run that
//! finds nothing changes nothing.

use std::time::Duration;

use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::queue::RecoverResumesInput;
use crate::repo::{self, tenant_sql};
use crate::tenancy::{SystemTx, TenantTx};

use super::hooks::RepairedParses;
use super::job::{ResumeJobs, Retry, active_grant};

/// The most candidates one task of a recovery run visits.
const BATCH: i64 = 100;

/// The reads of one batch before the run goes on without its organization.
const BATCH_TRIES: u32 = 5;

/// The candidates that hold AI-derived data bound to a grant, a `pending` parse, or a resume
/// without a parse.
const CANDIDATES: &str = "\
SELECT c.id, c.business_unit_id FROM candidates c
WHERE /*tenant*/c.organization_id = $1 AND ($2::uuid IS NULL OR c.id > $2)
  AND (EXISTS (SELECT 1 FROM resume_parses p
               WHERE p.organization_id = c.organization_id
                 AND p.business_unit_id = c.business_unit_id AND p.candidate_id = c.id
                 AND (p.consent_grant_id IS NOT NULL OR p.status = 'pending'))
    OR EXISTS (SELECT 1 FROM candidate_skill_embeddings s
               WHERE s.organization_id = c.organization_id AND s.business_unit_id = c.business_unit_id
                 AND s.candidate_id = c.id
                 AND s.consent_grant_id IS NOT NULL)
    OR EXISTS (SELECT 1 FROM application_fit_evaluations e
               WHERE e.organization_id = c.organization_id AND e.business_unit_id = c.business_unit_id
                 AND e.candidate_id = c.id)
    OR EXISTS (SELECT 1 FROM fit_explanations x
               WHERE x.organization_id = c.organization_id AND x.business_unit_id = c.business_unit_id
                 AND x.candidate_id = c.id
                 AND x.consent_grant_id IS NOT NULL)
    OR EXISTS (SELECT 1 FROM candidate_documents d
               WHERE d.organization_id = c.organization_id AND d.business_unit_id = c.business_unit_id
                 AND d.candidate_id = c.id
                 AND d.kind = 'resume' AND d.review_status = 'accepted'
                 AND NOT EXISTS (SELECT 1 FROM resume_parses p
                                 WHERE p.organization_id = d.organization_id
                                   AND p.business_unit_id = d.business_unit_id
                                   AND p.document_id = d.id)))
ORDER BY c.id
LIMIT $3";

/// Whether any AI-derived row is of a grant other than `$4`, the active one.
const STALE: &str = "\
SELECT EXISTS (SELECT 1 FROM resume_parses
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                 AND candidate_id = $3 AND consent_grant_id IS NOT NULL
                 AND consent_grant_id IS DISTINCT FROM $4)
    OR EXISTS (SELECT 1 FROM candidate_skill_embeddings
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                 AND candidate_id = $3 AND consent_grant_id IS DISTINCT FROM $4)
    OR EXISTS (SELECT 1 FROM application_fit_evaluations
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                 AND candidate_id = $3 AND consent_grant_id IS DISTINCT FROM $4)
    OR EXISTS (SELECT 1 FROM fit_explanations
               WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                 AND candidate_id = $3 AND consent_grant_id IS NOT NULL
                 AND consent_grant_id IS DISTINCT FROM $4)";

/// What one candidate needed.
struct Repaired {
    purge: bool,
    parses: RepairedParses,
}

impl ResumeJobs {
    /// One task of a recovery run: a batch of one organization's candidates. Returns where the
    /// run continues, or `None` when it is done.
    pub async fn recover(
        &self,
        input: RecoverResumesInput,
    ) -> Result<Option<RecoverResumesInput>, Retry> {
        self.recover_batch(input, BATCH).await
    }

    /// [`Self::recover`] with batches of `limit` candidates. A candidate that fails is left for
    /// the next day's run, so it never holds back the others, and so is an organization whose
    /// batch cannot be read.
    pub async fn recover_batch(
        &self,
        input: RecoverResumesInput,
        limit: i64,
    ) -> Result<Option<RecoverResumesInput>, Retry> {
        let organization = match input.organization_id {
            Some(id) => OrganizationId::from_uuid(id),
            None => match self.organization_after(None).await? {
                Some(first) => first,
                None => return Ok(None),
            },
        };
        let rows = match self
            .read_batch(organization, input.after_candidate_id, limit)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(
                    organization_id = %organization.as_uuid(),
                    %error,
                    "resume recovery could not read an organization's batch"
                );
                return self.next_organization(organization).await;
            }
        };
        let (mut purges, mut parses, mut requeued, mut failed) = (0_u64, 0, 0, 0_u64);
        let mut last = None;
        for row in &rows {
            let candidate = CandidateId::from_uuid(row.try_get("id")?);
            let unit = BusinessUnitId::from_uuid(row.try_get("business_unit_id")?);
            last = Some(candidate.as_uuid());
            match self.repair(organization, unit, candidate).await {
                Ok(repaired) => {
                    purges += u64::from(repaired.purge);
                    parses += repaired.parses.inserted;
                    requeued += repaired.parses.requeued;
                }
                Err(_) => failed += 1,
            }
        }
        if purges > 0 || parses > 0 || requeued > 0 || failed > 0 {
            tracing::info!(
                organization_id = %organization.as_uuid(),
                candidates_to_purge = purges,
                parses_inserted = parses,
                parses_requeued = requeued,
                candidates_failed = failed,
                "resume recovery repaired a batch"
            );
        }
        if i64::try_from(rows.len()).is_ok_and(|found| found == limit) {
            return Ok(Some(RecoverResumesInput {
                organization_id: Some(organization.as_uuid()),
                after_candidate_id: last,
            }));
        }
        self.next_organization(organization).await
    }

    /// [`Self::batch`], read again after a short wait, so that a passing database failure does
    /// not leave the organization until the next day's run.
    async fn read_batch(
        &self,
        organization: OrganizationId,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<PgRow>, DbError> {
        let mut tries = 1;
        loop {
            match self.batch(organization, after, limit).await {
                Err(_) if tries < BATCH_TRIES => {
                    let jitter = u64::from(Uuid::new_v4().as_bytes()[0]);
                    tokio::time::sleep(Duration::from_millis(100 * u64::from(tries) + jitter))
                        .await;
                    tries += 1;
                }
                read => return read,
            }
        }
    }

    async fn batch(
        &self,
        organization: OrganizationId,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<PgRow>, DbError> {
        let mut tx = self.begin(organization).await?;
        let rows = sqlx::query(&tenant_sql(CANDIDATES))
            .bind(organization.as_uuid())
            .bind(after)
            .bind(limit)
            .fetch_all(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// Where the run continues after an organization.
    async fn next_organization(
        &self,
        organization: OrganizationId,
    ) -> Result<Option<RecoverResumesInput>, Retry> {
        Ok(self
            .organization_after(Some(organization.as_uuid()))
            .await?
            .map(|next| RecoverResumesInput {
                organization_id: Some(next.as_uuid()),
                after_candidate_id: None,
            }))
    }

    /// System scope: the next organization in ID order. It returns an ID only.
    async fn organization_after(
        &self,
        after: Option<Uuid>,
    ) -> Result<Option<OrganizationId>, DbError> {
        let mut tx = SystemTx::begin(&self.pool).await?;
        let id: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM organizations WHERE $1::uuid IS NULL OR id > $1 ORDER BY id LIMIT 1",
        )
        .bind(after)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id.map(OrganizationId::from_uuid))
    }

    /// One transaction that locks the candidate first.
    async fn repair(
        &self,
        organization: OrganizationId,
        unit: BusinessUnitId,
        candidate: CandidateId,
    ) -> Result<Repaired, DbError> {
        let mut tx: TenantTx = self.begin(organization).await?;
        let mut repaired = Repaired {
            purge: false,
            parses: RepairedParses::default(),
        };
        let Some(holder) = repo::candidates::get_for_update(&mut tx, unit, candidate).await? else {
            return Ok(repaired);
        };
        let now = self.clock.now();
        let grant = active_grant(&mut tx, unit, candidate, now)
            .await?
            .map(|proof| proof.consent_id().as_uuid());
        repaired.purge = sqlx::query_scalar(&tenant_sql(STALE))
            .bind(organization.as_uuid())
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(grant)
            .fetch_one(tx.conn())
            .await?;
        let hooks = self.hooks();
        if repaired.purge {
            hooks.purge(&mut tx, unit, candidate).await?;
        }
        repaired.parses = hooks.repair_parses(&mut tx, &holder, now).await?;
        tx.commit().await?;
        Ok(repaired)
    }
}
