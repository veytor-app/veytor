//! The confirmation of a submission by the code sent to its phone (ADR 0010 section 5,
//! **Verification** step 2; ADR 0014 A2). The proof itself is `identity::verify::prove`.
//!
//! Lock order: the advisory lock of the number's confirmations, the recorded holders' candidate
//! rows, the application, the job, the first stage, the submission, the challenge, and the number
//! lock exclusive as the last one. A confirmed submission ends the attempt before the last two:
//! the erasure of its candidate takes the number lock before the submission.

use uuid::Uuid;

use super::*;
use crate::candidates::identity::{Decision, Holder, ProofKind, resolve};
use crate::repo::number_locks;

/// What a proven code of a challenge did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ByCode {
    /// The challenge is not a submission's: the caller finalizes it as a sign-in.
    NotSubmission,
    /// The code confirms nothing; a new one is needed.
    Invalid,
    Confirmed(Confirmation),
}

const CHALLENGE: &str = "SELECT c.organization_id, c.submission_id, c.phone_digest, c.issue_seq,
    s.business_unit_id
FROM identity_challenges c
LEFT JOIN application_submissions s
  ON s.organization_id = c.organization_id AND s.id = c.submission_id
WHERE c.id = $1 AND c.purpose = 'submission_confirm'";

const RECORDED: &str = "SELECT c.id, c.phone_revision FROM candidates c
JOIN identity_delivery_holders h ON h.candidate_id = c.id AND h.challenge_id = $4
  AND h.phone_revision = c.phone_revision
WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = $2 AND c.phone_digest = $3
  AND c.anonymized_at IS NULL
ORDER BY c.id FOR UPDATE OF c";

const HOLDERS: &str = "SELECT id, business_unit_id, phone_revision FROM candidates
WHERE /*tenant*/organization_id = $1 AND phone_digest = $2 AND anonymized_at IS NULL";

const NEWER_MARKS: &str = "SELECT business_unit_id FROM identity_number_marks
WHERE /*tenant*/organization_id = $1 AND phone_digest = $2 AND touched_seq > $3";

const CONSUME: &str = "UPDATE identity_challenges SET used_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND verified_at IS NOT NULL AND used_at IS NULL
  AND expires_at > to_timestamp($3::float8 / 1000000)
RETURNING EXISTS (SELECT 1 FROM identity_deliveries
                  WHERE challenge_id = $2 AND delivery IN ('claimed', 'sent', 'ambiguous')
                    AND dispatched_attempt = send_attempts)";

const EVIDENCE: &str = "INSERT INTO identity_evidence_links
    (evidence_id, organization_id, business_unit_id, candidate_id, challenge_id)
VALUES ($1, $2, $3, $4, $5)";

/// An enrolled phone refreshes the date its lapse is counted from. A lapsed one does not.
const REFRESH: &str = "UPDATE candidates SET phone_enrolled_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND phone_enrolled_at IS NOT NULL
  AND phone_enrolled_at + interval '12 months' > to_timestamp($4::float8 / 1000000)";

/// A candidate that a proof of its phone created is enrolled with it.
const ENROLL: &str = "UPDATE candidates
SET phone_enrolled_at = to_timestamp($4::float8 / 1000000),
    phone_enrollment_seq = nextval('identity_order_seq')
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

fn holder(row: &sqlx::postgres::PgRow) -> Result<Holder, sqlx::Error> {
    Ok(Holder {
        candidate_id: CandidateId::from_uuid(row.try_get("id")?),
        phone_revision: row.try_get("phone_revision")?,
    })
}

impl Confirming<'_> {
    /// Confirms the submission of `challenge`, whose code was just proven.
    pub async fn by_code(&self, challenge: Uuid) -> Result<ByCode, ConfirmError> {
        match self.code_attempt(challenge).await {
            Ok(outcome) => Ok(outcome),
            Err(Stop::Dropped(error) | Stop::Fail(error)) => Err(error),
            // A staff write took the number meanwhile: this code cannot reach that record.
            Err(Stop::Retry) => Ok(ByCode::Invalid),
        }
    }

    async fn code_attempt(&self, challenge: Uuid) -> Result<ByCode, Stop> {
        let mut system = SystemTx::begin_read_committed(self.pool).await?;
        let row = sqlx::query(CHALLENGE)
            .bind(challenge)
            .fetch_optional(system.conn())
            .await?;
        system.rollback().await?;
        let Some(row) = row else {
            return Ok(ByCode::NotSubmission);
        };
        let Some(unit) = row.try_get::<Option<Uuid>, _>("business_unit_id")? else {
            return Ok(ByCode::Invalid);
        };
        let id = ApplicationSubmissionId::from_uuid(row.try_get("submission_id")?);
        let digest: [u8; 32] = row
            .try_get::<Vec<u8>, _>("phone_digest")?
            .try_into()
            .map_err(|_| DbError::Query("a proof digest is not 32 bytes".into()))?;
        let issue_seq: i64 = row.try_get("issue_seq")?;
        let mut proven = Proven {
            method: Method::PhoneCode {
                challenge,
                issue_seq,
                exclusive: false,
            },
            organization: OrganizationId::from_uuid(row.try_get("organization_id")?),
            unit: BusinessUnitId::from_uuid(unit),
            digest,
            evidence_message_id: crate::identity::verify::new_evidence_id(),
            linked: None,
            candidate: None,
        };
        let organization = proven.organization.as_uuid();
        let unit = proven.unit;
        let scope = TenantScope::new(proven.organization);
        let mut tx = TenantTx::begin_read_committed(self.pool, &scope).await?;
        let Some(seen) = read_submission(&mut tx, &proven, id).await? else {
            return Ok(ByCode::Invalid);
        };
        let phone = seen
            .contact
            .phone
            .clone()
            .ok_or_else(|| DbError::Query("a phone submission holds no phone".into()))?;
        lock_key(&mut tx, &digest).await?;
        let recorded = sqlx::query(&tenant_sql(RECORDED))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(&digest[..])
            .bind(challenge)
            .fetch_all(tx.conn())
            .await?
            .iter()
            .map(holder)
            .collect::<Result<Vec<_>, _>>()?;
        // The holder this confirmation would attach to, so its application is locked in order.
        let expected = recorded.iter().map(|holder| holder.candidate_id).min();
        // A talent pool submission is confirmed by email only.
        let job_id = seen.job.ok_or(ConfirmError::NotFound)?;
        let application = self.application(&mut tx, unit, expected, job_id).await?;
        let job = repo::jobs::get_for_share(&mut tx, unit, job_id)
            .await?
            .ok_or(ConfirmError::NotFound)?;
        if application.is_none() {
            repo::applications::first_active_stage(&mut tx, unit, job_id).await?;
        }
        sqlx::query(&tenant_sql(LOCK_SUBMISSIONS))
            .bind(organization)
            .bind(&[id.as_uuid()][..])
            .fetch_all(tx.conn())
            .await?;
        let Some(submission) = read_submission(&mut tx, &proven, id).await? else {
            return Ok(ByCode::Invalid);
        };
        // Nothing is left to confirm, so this stops before the number lock: the erasure of the
        // submission's candidate holds that lock while it waits for the submission.
        if submission.confirmed.is_some() {
            return Ok(ByCode::Invalid);
        }
        sqlx::query(&tenant_sql(
            "SELECT 1 FROM identity_challenges
             WHERE /*tenant*/organization_id = $1 AND id = $2 FOR UPDATE",
        ))
        .bind(organization)
        .bind(challenge)
        .fetch_optional(tx.conn())
        .await?;
        number_locks::lock(&mut tx, self.keys, [phone.as_str()]).await?;
        // The clock is read after every lock is held: a wait behind one extends nothing.
        let now = self.clock.now();
        let authorized: Option<bool> = sqlx::query_scalar(&tenant_sql(CONSUME))
            .bind(organization)
            .bind(challenge)
            .bind(micros(now))
            .fetch_optional(tx.conn())
            .await?;
        if authorized != Some(true) {
            return Ok(ByCode::Invalid);
        }
        let oldest = now.checked_sub(CONFIRMABLE_FOR).unwrap_or(Timestamp::MIN);
        if submission.created_at <= oldest {
            tx.commit().await?;
            return Ok(ByCode::Invalid);
        }
        let all = sqlx::query(&tenant_sql(HOLDERS))
            .bind(organization)
            .bind(&digest[..])
            .fetch_all(tx.conn())
            .await?;
        let mut unit_holders = Vec::new();
        for row in &all {
            if row.try_get::<Uuid, _>("business_unit_id")? == unit.as_uuid() {
                unit_holders.push(holder(row)?);
            }
        }
        let marked: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(NEWER_MARKS))
            .bind(organization)
            .bind(&digest[..])
            .bind(issue_seq)
            .fetch_all(tx.conn())
            .await?;
        let decision = resolve(
            ProofKind::Phone,
            &unit_holders,
            &recorded,
            marked.contains(&unit.as_uuid()),
        );
        let holder = match decision {
            Decision::Attach(candidate) => Some(candidate),
            Decision::Create => None,
            // The challenge stays used; the submission waits for a new code.
            Decision::Refuse => {
                tx.commit().await?;
                return Ok(ByCode::Invalid);
            }
        };
        if let Some(refusal) = refusal(&mut tx, unit, &job).await? {
            tx.rollback().await?;
            self.drop_for_closed_job(&proven, id, job_id).await?;
            return Err(refusal.into());
        }
        proven.method = Method::PhoneCode {
            challenge,
            issue_seq,
            exclusive: all.is_empty() && marked.is_empty(),
        };
        let found = Found {
            id,
            submission,
            holder,
            application: application.filter(|_| holder == expected),
            now,
        };
        let outcome = self.complete(&mut tx, &proven, found, job_id).await;
        settle(tx, outcome).await.map(ByCode::Confirmed)
    }

    /// The evidence of a phone proof, and the enrollment of the phone it proved.
    pub(super) async fn record_code_proof(
        &self,
        tx: &mut TenantTx,
        proven: &Proven,
        candidate: CandidateId,
        created: bool,
        now: Timestamp,
    ) -> Result<(), DbError> {
        let Method::PhoneCode { challenge, .. } = proven.method else {
            return Ok(());
        };
        let organization = proven.organization.as_uuid();
        record_query(EVIDENCE);
        sqlx::query(EVIDENCE)
            .bind(&proven.evidence_message_id)
            .bind(organization)
            .bind(proven.unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(challenge)
            .execute(tx.conn())
            .await?;
        sqlx::query(&tenant_sql(if created { ENROLL } else { REFRESH }))
            .bind(organization)
            .bind(proven.unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(micros(now))
            .execute(tx.conn())
            .await?;
        Ok(())
    }
}
