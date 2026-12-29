//! The confirmation of a submission by the person who proves its email
//! (career-site-and-fast-apply §§7.6, 7.8; ADR 0014 A2 and A11).
//!
//! One `READ COMMITTED` tenant transaction. Lock order: the advisory lock of the proven key, the
//! unit row (without a job only), the holder's candidate row, the application, the job, the first
//! stage, the submissions in ascending ID order, the proof session. Everything is checked again,
//! on a fresh clock, after the last lock. A talent pool submission has no job, so no application,
//! job or stage (`talent_pool`).

use jiff::Timestamp;
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};
use sqlx::types::Json;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::ai::Clock;
use crate::candidates::identity::{Digest, DigestKeys, IdentityValues, identity_mismatch};
use crate::ids::ReferralLinkId;

pub mod phone;
mod talent_pool;
use crate::candidates::{self, ValidCandidate};
use crate::country_packs::CountryCode;
#[cfg(doc)]
use crate::country_packs::CountryPackRegistry;
use crate::country_packs::privacy::{Notice, NoticeKind, NoticeLocale, PrivacyProfile, Purpose};
use crate::db::DbError;
use crate::fast_apply::codes::CONFIRMABLE_FOR;
use crate::fast_apply::session::EmailProof;
use crate::fast_apply::{
    ConfirmedVia, IdentityField, IntakeDropReason, PendingConsent, SubmissionKind,
    SubmissionSource, SubmissionUpload, SubmittedContact, dispose,
};
use crate::ids::{
    ApplicationId, ApplicationSubmissionId, BusinessUnitId, CandidateDocumentId, CandidateId,
    ConsentId, JobId, OrganizationId,
};
use crate::jobs::{JobStatus, accepts_applications};
use crate::pipeline::applications::{self, ApplicationError, Dispatch, Intake};
use crate::pipeline::automations::StageEntryDispatch;
use crate::pipeline::events::{self, EventKind, NewEvent};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::consents::{
    ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity, grant_expiry, next_occurred_at,
};
use crate::queue::ResumeQueue;
use crate::repo;
use crate::repo::candidates::{Candidate, CreatedBy, WriteError};
use crate::repo::jobs::Job;
use crate::repo::phone_state;
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::resumes::hooks::Hooks;
use crate::resumes::location::record_addresses;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The submissions one application holds at most.
pub const SUBMISSIONS_PER_APPLICATION: i64 = 5;

/// What the confirmation did with the ticked purposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsentResult {
    Granted,
    NoneTicked,
    /// A phone proof created the candidate, but the number is not exclusively theirs.
    NotRecorded,
    /// A phone proof attached to a record the number cannot grant for.
    PortalOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confirmation {
    pub confirmed_at: Timestamp,
    pub consent: ConsentResult,
    pub granted: Vec<Purpose>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfirmError {
    /// No live session, or it no longer binds to the proven email.
    #[error("the session is not valid")]
    Unauthenticated,
    /// Unknown, expired, or made under another email or unit.
    #[error("the submission was not found")]
    NotFound,
    /// The application holds its maximum of submissions. This one is deleted.
    #[error("the application holds too many submissions")]
    SubmissionCap,
    /// The job closed before the proof. This submission is deleted.
    #[error("the job does not accept applications")]
    JobState(JobStatus),
    /// The job is open, but its unit was archived before the proof. This submission is deleted,
    /// as for a job that closed.
    #[error("the job does not accept applications")]
    UnitArchived,
    /// The talent pool consent can no longer be granted: its notice changed, or the candidate
    /// is to be erased. This submission is deleted.
    #[error("a privacy notice changed")]
    NoticeChanged,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for ConfirmError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

/// How one attempt ends short of a confirmation.
enum Stop {
    /// A staff write created a holder of the email while this one did: start again.
    Retry,
    /// The submission was deleted, which must be committed, and this is the answer.
    Dropped(ConfirmError),
    Fail(ConfirmError),
}

impl<E: Into<ConfirmError>> From<E> for Stop {
    fn from(error: E) -> Self {
        Self::Fail(error.into())
    }
}

impl From<ApplicationError> for Stop {
    fn from(error: ApplicationError) -> Self {
        Self::Fail(match error {
            ApplicationError::Database(error) => ConfirmError::Db(error),
            ApplicationError::JobState(status) => ConfirmError::JobState(status),
            other => ConfirmError::Db(DbError::Query(other.to_string().into())),
        })
    }
}

/// How the contact key was proven.
#[derive(Clone, Copy)]
enum Method {
    EmailLink,
    PhoneCode {
        challenge: Uuid,
        issue_seq: i64,
        /// No candidate held the number and no unit's mark was newer than the request, read
        /// under the number lock before anything was created.
        exclusive: bool,
    },
}

/// What the confirmation reads from the session or the challenge, before any lock.
struct Proven {
    method: Method,
    organization: OrganizationId,
    unit: BusinessUnitId,
    digest: [u8; 32],
    evidence_message_id: String,
    /// The linked submission of a confirmation session.
    linked: Option<Uuid>,
    /// The candidate of a portal session.
    candidate: Option<CandidateId>,
}

const FIND_CONFIRMATION: &str = "SELECT organization_id, business_unit_id, proof_key_digest,
    evidence_message_id, application_submission_id AS linked, NULL::uuid AS candidate_id
FROM application_confirmation_sessions
WHERE token_sha256 = $1 AND revoked_at IS NULL AND expires_at > to_timestamp($2::float8 / 1000000)";

const FIND_PORTAL: &str = "SELECT organization_id, business_unit_id, proof_key_digest,
    evidence_message_id, NULL::uuid AS linked, candidate_id
FROM portal_sessions
WHERE token_sha256 = $1 AND proof_kind = 'email'
  AND idle_expires_at > to_timestamp($2::float8 / 1000000)
  AND absolute_expires_at > to_timestamp($2::float8 / 1000000)";

const LOCK_CONFIRMATION: &str = "SELECT (extract(epoch FROM expires_at) * 1000000)::bigint
FROM application_confirmation_sessions
WHERE /*tenant*/organization_id = $1 AND token_sha256 = $2 AND revoked_at IS NULL
  AND expires_at > to_timestamp($3::float8 / 1000000)
FOR UPDATE";

const LOCK_PORTAL: &str = "SELECT
    (extract(epoch FROM LEAST(idle_expires_at, absolute_expires_at)) * 1000000)::bigint
FROM portal_sessions
WHERE /*tenant*/organization_id = $1 AND token_sha256 = $2
  AND idle_expires_at > to_timestamp($3::float8 / 1000000)
  AND absolute_expires_at > to_timestamp($3::float8 / 1000000)
FOR UPDATE";

const SUBMISSION: &str = "SELECT job_id, contact_key_digest, submitted_contact, tax_id_digest,
    upload, knockout_flagged, privacy_notice ->> 'locale' AS locale, source, source_detail,
    referral_link_id, pending_consents,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM confirmed_at) * 1000000)::bigint AS confirmed_at, candidate_id
FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND contact_key_kind = $4";

const LOCK_SUBMISSIONS: &str = "SELECT id FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND id = ANY($2)
ORDER BY id FOR UPDATE";

const HOLDER: &str = "SELECT id FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND email = $3
  AND anonymized_at IS NULL
FOR UPDATE";

const APPLICATION: &str = "SELECT id, source FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND job_id = $4
FOR UPDATE";

const CONFIRMED_COUNT: &str = "SELECT count(*) FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3";

const ATTRIBUTE: &str = "UPDATE applications SET source = $3, source_detail = $4,
    knockout_flagged = $5
WHERE /*tenant*/organization_id = $1 AND id = $2";

const FLAG: &str = "UPDATE applications SET knockout_flagged = true
WHERE /*tenant*/organization_id = $1 AND id = $2 AND source <> 'staff'";

const SAME_FILE: &str = "SELECT object_key FROM candidate_documents
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND sha256 = $4
ORDER BY created_at, id LIMIT 1";

const INSERT_DOCUMENT: &str = "INSERT INTO candidate_documents
    (id, organization_id, business_unit_id, candidate_id, application_id, kind, object_key,
     content_kind, size_bytes, sha256, file_name, created_at)
VALUES ($2, $1, $3, $4, $5, 'resume', $6, $7, $8, $9, $10,
    to_timestamp($11::float8 / 1000000))";

const CONFIRM: &str = "UPDATE application_submissions
SET candidate_id = $3, application_id = $4, document_id = $5, kind = $6,
    confirmed_at = to_timestamp($7::float8 / 1000000), confirmed_via = $8,
    identity_mismatch = $9, pending_consents = '[]',
    upload = jsonb_set(upload, '{object_key}', to_jsonb($10::text))
WHERE /*tenant*/organization_id = $1 AND id = $2 AND confirmed_at IS NULL";

const GRANTED_AT: &str = "SELECT purpose FROM privacy_consents
WHERE /*tenant*/organization_id = $1 AND candidate_id = $2 AND source = 'application_form'
  AND occurred_at >= to_timestamp($3::float8 / 1000000)
  AND occurred_at < to_timestamp($3::float8 / 1000000) + interval '1 millisecond'";

/// What the confirmation reads of the submission. Candidate PII: no `Debug`.
struct Submission {
    /// `None` for the talent pool.
    job: Option<JobId>,
    contact: SubmittedContact,
    tax_id: Option<Vec<u8>>,
    upload: SubmissionUpload,
    flagged: bool,
    locale: NoticeLocale,
    source: SubmissionSource,
    source_detail: Option<String>,
    referral_link: Option<ReferralLinkId>,
    pending: Vec<PendingConsent>,
    created_at: Timestamp,
    /// When it was confirmed, and for whom.
    confirmed: Option<(Timestamp, CandidateId)>,
}

fn json<T: DeserializeOwned>(row: &sqlx::postgres::PgRow, column: &str) -> Result<T, DbError> {
    let Json(value) = row.try_get::<Json<T>, _>(column)?;
    Ok(value)
}

async fn read_submission(
    tx: &mut TenantTx,
    proven: &Proven,
    id: ApplicationSubmissionId,
) -> Result<Option<Submission>, DbError> {
    let Some(row) = sqlx::query(&tenant_sql(SUBMISSION))
        .bind(proven.organization.as_uuid())
        .bind(proven.unit.as_uuid())
        .bind(id.as_uuid())
        .bind(match proven.method {
            Method::EmailLink => "email",
            Method::PhoneCode { .. } => "phone",
        })
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    if row.try_get::<Vec<u8>, _>("contact_key_digest")? != proven.digest {
        return Ok(None);
    }
    let source: String = row.try_get("source")?;
    let confirmed = row
        .try_get::<Option<i64>, _>("confirmed_at")?
        .zip(row.try_get::<Option<Uuid>, _>("candidate_id")?)
        .map(|(at, candidate)| (from_micros(at), CandidateId::from_uuid(candidate)));
    Ok(Some(Submission {
        job: row
            .try_get::<Option<Uuid>, _>("job_id")?
            .map(JobId::from_uuid),
        contact: json(&row, "submitted_contact")?,
        tax_id: row.try_get("tax_id_digest")?,
        upload: json(&row, "upload")?,
        flagged: row.try_get("knockout_flagged")?,
        locale: NoticeLocale::parse(&row.try_get::<String, _>("locale")?)
            .unwrap_or(NoticeLocale::EnUs),
        source: SubmissionSource::parse(&source)
            .ok_or_else(|| DbError::Query("a submission holds an unknown source".into()))?,
        source_detail: row.try_get("source_detail")?,
        referral_link: row
            .try_get::<Option<Uuid>, _>("referral_link_id")?
            .map(ReferralLinkId::from_uuid),
        pending: json(&row, "pending_consents")?,
        created_at: from_micros(row.try_get("created_at")?),
        confirmed,
    }))
}

/// The session of `proof`, read without a lock.
async fn prove(
    pool: &PgPool,
    proof: &EmailProof,
    now: Timestamp,
) -> Result<Option<Proven>, DbError> {
    let (sql, hash) = match proof {
        EmailProof::Confirmation(token) => (FIND_CONFIRMATION, token.hash()),
        EmailProof::Portal(token) => (FIND_PORTAL, token.hash()),
    };
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let row = sqlx::query(sql)
        .bind(&hash[..])
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    tx.rollback().await?;
    row.map(|row| {
        let digest: Vec<u8> = row.try_get("proof_key_digest")?;
        Ok(Proven {
            method: Method::EmailLink,
            organization: OrganizationId::from_uuid(row.try_get("organization_id")?),
            unit: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
            digest: digest
                .try_into()
                .map_err(|_| DbError::Query("a proof digest is not 32 bytes".into()))?,
            evidence_message_id: row.try_get("evidence_message_id")?,
            linked: row.try_get("linked")?,
            candidate: row
                .try_get::<Option<Uuid>, _>("candidate_id")?
                .map(CandidateId::from_uuid),
        })
    })
    .transpose()
}

/// Serializes the confirmations of one proven email, also while no candidate row exists
/// (ADR 0014 A2).
pub(crate) async fn lock_key(tx: &mut TenantTx, digest: &[u8; 32]) -> Result<(), DbError> {
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.confirmation-key.v1\0");
    hasher.update(tx.organization_id().as_uuid());
    hasher.update(digest);
    let hash: [u8; 32] = hasher.finalize().into();
    let mut key = [0; 8];
    key.copy_from_slice(&hash[..8]);
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(key))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// What a confirmation needs beyond the proof and the submission it names.
pub struct Confirming<'a> {
    pub pool: &'a PgPool,
    pub keys: &'a DigestKeys,
    pub queue: &'a dyn StageEntryDispatch,
    pub resumes: &'a dyn ResumeQueue,
    pub clock: &'a dyn Clock,
    pub trace_id: Option<TraceId>,
    /// The privacy profile of a country, which says how long a talent-pool grant lasts.
    /// Production passes [`CountryPackRegistry::privacy_profile`].
    pub privacy_profile: fn(CountryCode) -> PrivacyProfile,
}

impl Confirming<'_> {
    /// Confirms `submission` on the proof of its email. Idempotent. A portal session counts only
    /// while its candidate is the holder of the email it proved, read under the candidate lock.
    pub async fn by_email(
        &self,
        proof: &EmailProof,
        submission: ApplicationSubmissionId,
    ) -> Result<Confirmation, ConfirmError> {
        match self.attempt(proof, submission).await {
            Ok(confirmation) => Ok(confirmation),
            Err(Stop::Dropped(error) | Stop::Fail(error)) => Err(error),
            // The staff write committed, so the next attempt attaches to its candidate.
            Err(Stop::Retry) => match self.attempt(proof, submission).await {
                Ok(confirmation) => Ok(confirmation),
                Err(Stop::Dropped(error) | Stop::Fail(error)) => Err(error),
                Err(Stop::Retry) => Err(ConfirmError::Db(DbError::Query(
                    "a confirmation collided twice".into(),
                ))),
            },
        }
    }

    async fn attempt(
        &self,
        proof: &EmailProof,
        id: ApplicationSubmissionId,
    ) -> Result<Confirmation, Stop> {
        let proven = prove(self.pool, proof, self.clock.now())
            .await?
            .ok_or(ConfirmError::Unauthenticated)?;
        let organization = proven.organization.as_uuid();
        let unit = proven.unit;
        let scope = TenantScope::new(proven.organization);
        let mut tx = TenantTx::begin_read_committed(self.pool, &scope).await?;
        let seen = read_submission(&mut tx, &proven, id)
            .await?
            .ok_or(ConfirmError::NotFound)?;
        lock_key(&mut tx, &proven.digest).await?;
        let email = seen
            .contact
            .email
            .as_deref()
            .ok_or(ConfirmError::NotFound)?;
        // Without a job, the unit's country decides whether a candidate is stored at all, so it
        // must not change under the confirmation. A unit change locks the unit, then its
        // candidates: this is taken before the holder.
        if seen.job.is_none() {
            repo::business_units::country_code_for_share(&mut tx, unit)
                .await?
                .ok_or(ConfirmError::NotFound)?;
        }
        let holder: Option<Uuid> = sqlx::query_scalar(&tenant_sql(HOLDER))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(email)
            .fetch_optional(tx.conn())
            .await?;
        let holder = holder.map(CandidateId::from_uuid);
        // A portal session proves the email only while its candidate still holds it.
        if proven.candidate.is_some() && proven.candidate != holder {
            return Err(ConfirmError::Unauthenticated.into());
        }

        let mut application = None;
        let mut job = None;
        if let Some(job_id) = seen.job {
            application = self.application(&mut tx, unit, holder, job_id).await?;
            job = Some(
                repo::jobs::get_for_share(&mut tx, unit, job_id)
                    .await?
                    .ok_or(ConfirmError::NotFound)?,
            );
            if application.is_none() {
                repo::applications::first_active_stage(&mut tx, unit, job_id).await?;
            }
        }

        let mut ids = vec![id.as_uuid()];
        ids.extend(proven.linked);
        let locked = sqlx::query(&tenant_sql(LOCK_SUBMISSIONS))
            .bind(organization)
            .bind(&ids)
            .fetch_all(tx.conn())
            .await?;
        let submission = read_submission(&mut tx, &proven, id)
            .await?
            .ok_or(ConfirmError::NotFound)?;
        // The linked submission of the session must still be there.
        if proven.linked.is_some_and(|linked| {
            !locked
                .iter()
                .any(|row| row.try_get::<Uuid, _>("id").is_ok_and(|id| id == linked))
        }) {
            return Err(ConfirmError::Unauthenticated.into());
        }
        let (session_lock, hash) = match proof {
            EmailProof::Confirmation(token) => (LOCK_CONFIRMATION, token.hash()),
            EmailProof::Portal(token) => (LOCK_PORTAL, token.hash()),
        };
        // The expiry is compared again with the clock read after the wait for the session row: a
        // wait behind a lock extends nothing.
        let expires: i64 = sqlx::query_scalar(&tenant_sql(session_lock))
            .bind(organization)
            .bind(&hash[..])
            .bind(micros(self.clock.now()))
            .fetch_optional(tx.conn())
            .await?
            .ok_or(ConfirmError::Unauthenticated)?;
        let now = self.clock.now();
        if from_micros(expires) <= now {
            return Err(ConfirmError::Unauthenticated.into());
        }

        if let Some((confirmed_at, candidate)) = submission.confirmed {
            return Ok(replay(&mut tx, candidate, confirmed_at).await?);
        }
        let oldest = now.checked_sub(CONFIRMABLE_FOR).unwrap_or(Timestamp::MIN);
        if submission.created_at <= oldest {
            return Err(ConfirmError::NotFound.into());
        }
        // A submission's job never changes, so the two reads agree.
        let job_id = submission.job;
        let found = Found {
            id,
            submission,
            holder,
            application,
            now,
        };
        let outcome = match job.zip(job_id) {
            Some((job, job_id)) => {
                if let Some(refusal) = refusal(&mut tx, unit, &job).await? {
                    tx.rollback().await?;
                    self.drop_for_closed_job(&proven, id, job_id).await?;
                    return Err(refusal.into());
                }
                self.complete(&mut tx, &proven, found, job_id).await
            }
            None => self.complete_talent_pool(&mut tx, &proven, found).await,
        };
        settle(tx, outcome).await
    }

    /// The holder's application to the job, locked: its ID and source.
    async fn application(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        holder: Option<CandidateId>,
        job: JobId,
    ) -> Result<Option<(Uuid, String)>, DbError> {
        let Some(candidate) = holder else {
            return Ok(None);
        };
        let row = sqlx::query(&tenant_sql(APPLICATION))
            .bind(tx.organization_id().as_uuid())
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(job.as_uuid())
            .fetch_optional(tx.conn())
            .await?;
        row.map(|row| Ok((row.try_get("id")?, row.try_get("source")?)))
            .transpose()
    }

    /// Writes the confirmation of a submission whose holder and application were read under
    /// their locks. The caller commits, also on [`Stop::Dropped`].
    async fn complete(
        &self,
        tx: &mut TenantTx,
        proven: &Proven,
        found: Found,
        job: JobId,
    ) -> Result<Confirmation, Stop> {
        let Found {
            id,
            submission,
            holder,
            application,
            now,
        } = found;
        let organization = proven.organization.as_uuid();
        let unit = proven.unit;
        let (candidate, created) = match holder {
            Some(candidate) => {
                let candidate = repo::candidates::get_for_update(tx, unit, candidate)
                    .await?
                    .ok_or(ConfirmError::NotFound)?;
                (candidate, false)
            }
            None => (
                self.create_candidate(tx, proven, &submission, now).await?,
                true,
            ),
        };

        let (application, kind) = match &application {
            None => {
                let application = applications::create(
                    tx,
                    unit,
                    Intake {
                        job,
                        candidate: candidate.id,
                        created_by: CreatedBy::Candidate(candidate.id),
                        dispatch: Dispatch::Enqueue,
                        source: submission.source.as_str(),
                        referral_link: submission.referral_link,
                        trace_id: self.trace_id.clone(),
                        at: now,
                    },
                    self.queue,
                )
                .await?;
                sqlx::query(&tenant_sql(ATTRIBUTE))
                    .bind(organization)
                    .bind(application.as_uuid())
                    .bind(submission.source.as_str())
                    .bind(submission.source_detail.as_deref())
                    .bind(submission.flagged)
                    .execute(tx.conn())
                    .await?;
                (application, SubmissionKind::Initial)
            }
            Some((application, source)) => {
                let confirmed: i64 = sqlx::query_scalar(&tenant_sql(CONFIRMED_COUNT))
                    .bind(organization)
                    .bind(unit.as_uuid())
                    .bind(application)
                    .fetch_one(tx.conn())
                    .await?;
                if confirmed >= SUBMISSIONS_PER_APPLICATION {
                    dispose::unconfirmed(tx, id.as_uuid(), now).await?;
                    super::count_drop(tx, unit, job, IntakeDropReason::Cap, now).await?;
                    self.audit_drop(tx, unit, job, "cap", now).await?;
                    return Err(Stop::Dropped(ConfirmError::SubmissionCap));
                }
                // Nothing changes at application level for an application staff created.
                if source != "staff" && submission.flagged {
                    sqlx::query(&tenant_sql(FLAG))
                        .bind(organization)
                        .bind(application)
                        .execute(tx.conn())
                        .await?;
                }
                applications::record_activity(tx, unit, &candidate, now).await?;
                events::record(
                    tx,
                    unit,
                    job,
                    NewEvent::new(EventKind::CandidatesChanged).applications([*application]),
                )
                .await?;
                self.audit(
                    tx,
                    unit,
                    candidate.id,
                    AuditEvent::ApplicationResubmitted {
                        application_id: *application,
                        job_id: job,
                    },
                    now,
                )
                .await?;
                (
                    ApplicationId::from_uuid(*application),
                    SubmissionKind::Resubmission,
                )
            }
        };
        crate::spam::detect::enqueue(tx, unit, application).await?;

        let (document, object_key) = write_document(
            tx,
            unit,
            candidate.id,
            Some(application),
            &submission.upload,
            now,
        )
        .await?;
        self.record_code_proof(tx, proven, candidate.id, created, now)
            .await?;
        let consent = self
            .consent(tx, proven, &candidate, created, &submission, now)
            .await?;
        self.mark_confirmed(
            tx,
            proven,
            &Confirmed {
                id,
                submission: &submission,
                candidate: &candidate,
                created,
                document,
                object_key: &object_key,
                application: Some((application, kind)),
                now,
            },
        )
        .await?;
        // Only the confirmation that creates the application credits a source (§7.7).
        let credited = kind == SubmissionKind::Initial;
        self.audit(
            tx,
            unit,
            candidate.id,
            AuditEvent::ApplicationSubmissionConfirmed {
                application_id: application.as_uuid(),
                job_id: job,
                confirmed_via: via(proven.method).as_str(),
                source: credited.then(|| submission.source.as_str()),
                referral_link_id: submission
                    .referral_link
                    .filter(|_| credited)
                    .map(ReferralLinkId::as_uuid),
            },
            now,
        )
        .await?;
        self.settle_candidate(tx, proven, &candidate, created, document, &consent, now)
            .await?;
        Ok(consent.into_confirmation(now))
    }

    /// Writes the confirmation on the submission.
    async fn mark_confirmed(
        &self,
        tx: &mut TenantTx,
        proven: &Proven,
        confirmed: &Confirmed<'_>,
    ) -> Result<(), DbError> {
        // A candidate this confirmation created holds nothing the submission could differ from.
        let mismatch = if confirmed.created {
            Vec::new()
        } else {
            mismatch(confirmed.submission, confirmed.candidate)
        };
        sqlx::query(&tenant_sql(CONFIRM))
            .bind(proven.organization.as_uuid())
            .bind(confirmed.id.as_uuid())
            .bind(confirmed.candidate.id.as_uuid())
            .bind(
                confirmed
                    .application
                    .map(|(application, _)| application.as_uuid()),
            )
            .bind(confirmed.document.as_uuid())
            .bind(confirmed.application.map(|(_, kind)| kind.as_str()))
            .bind(micros(confirmed.now))
            .bind(via(proven.method).as_str())
            .bind(
                mismatch
                    .iter()
                    .map(|field| field.as_str())
                    .collect::<Vec<_>>(),
            )
            .bind(confirmed.object_key)
            .execute(tx.conn())
            .await?;
        Ok(())
    }

    /// What a confirmation does last, whatever it was for.
    #[allow(clippy::too_many_arguments)]
    async fn settle_candidate(
        &self,
        tx: &mut TenantTx,
        proven: &Proven,
        candidate: &Candidate,
        created: bool,
        document: CandidateDocumentId,
        consent: &Consent,
        now: Timestamp,
    ) -> Result<(), DbError> {
        let unit = proven.unit;
        if created {
            self.audit(tx, unit, candidate.id, AuditEvent::CandidateCreated, now)
                .await?;
        }
        // The confirmed resume gets its parse in this transaction (resume matching spec §6.1),
        // and a grant runs what waited for it (§7.11).
        let hooks = Hooks {
            keys: self.keys,
            queue: self.resumes,
        };
        record_addresses(tx, self.keys, unit, candidate.id).await?;
        hooks
            .document_eligible(tx, unit, candidate.id, document.as_uuid(), now)
            .await?;
        if consent.granted.contains(&Purpose::AiScoring) {
            hooks.consent_granted(tx, unit, candidate.id).await?;
        }
        Ok(())
    }

    /// A candidate that holds only the proven key, with the submitted name and country.
    async fn create_candidate(
        &self,
        tx: &mut TenantTx,
        proven: &Proven,
        submission: &Submission,
        now: Timestamp,
    ) -> Result<Candidate, Stop> {
        let unit = proven.unit;
        let (email, phone) = match proven.method {
            Method::EmailLink => (submission.contact.email.clone(), None),
            Method::PhoneCode { .. } => (None, submission.contact.phone.clone()),
        };
        let controller = repo::business_units::get(tx, unit)
            .await?
            .ok_or(ConfirmError::NotFound)?;
        let unit_country = CountryCode::parse(&controller.country_code)
            .ok_or_else(|| DbError::Query("invalid business-unit country".into()))?;
        let country = submission
            .contact
            .country_code
            .as_deref()
            .and_then(CountryCode::parse);
        let profile = candidates::effective_profile(unit_country, country);
        let retention = candidates::retention_until(
            now,
            candidates::retention_days(&profile, controller.retention_days),
        );
        let id = CandidateId::new();
        let new = ValidCandidate {
            full_name: submission.contact.full_name.clone(),
            email,
            phone,
            tax_id: None,
            linkedin_url: None,
            country,
            postal_code: None,
            locale: submission.locale,
        };
        repo::candidates::create(
            tx,
            self.keys,
            unit,
            id,
            &new,
            CreatedBy::Candidate(id),
            now,
            retention,
        )
        .await
        .map_err(|error| match error {
            WriteError::KeyHeld(_) => Stop::Retry,
            WriteError::Database(error) => Stop::Fail(ConfirmError::Db(error)),
        })
    }

    /// Records the ticked consents the proof may give.
    async fn consent(
        &self,
        tx: &mut TenantTx,
        proven: &Proven,
        candidate: &Candidate,
        created: bool,
        submission: &Submission,
        now: Timestamp,
    ) -> Result<Consent, ConfirmError> {
        let refused = match proven.method {
            _ if submission.pending.is_empty() => None,
            Method::EmailLink => None,
            Method::PhoneCode { exclusive, .. } if created => {
                (!exclusive).then_some(ConsentResult::NotRecorded)
            }
            Method::PhoneCode { issue_seq, .. } => {
                phone_state::grant_gate(tx, proven.unit, candidate.id, issue_seq, now)
                    .await?
                    .err()
                    .map(|_| ConsentResult::PortalOnly)
            }
        };
        let granted = if refused.is_some() {
            Vec::new()
        } else {
            self.grant(tx, proven, candidate, submission, now).await?
        };
        Ok(Consent { granted, refused })
    }

    /// The consents the person ticked, for each notice that is still current.
    async fn grant(
        &self,
        tx: &mut TenantTx,
        proven: &Proven,
        candidate: &Candidate,
        submission: &Submission,
        now: Timestamp,
    ) -> Result<Vec<Purpose>, ConfirmError> {
        let unit = proven.unit;
        let residence = candidate.country;
        let candidate = candidate.id;
        if submission.pending.is_empty()
            || repo::privacy_requests::erasure_scheduled(tx, unit, candidate).await?
        {
            return Ok(Vec::new());
        }
        let controller = repo::business_units::get(tx, unit)
            .await?
            .ok_or(ConfirmError::NotFound)?;
        let country = CountryCode::parse(&controller.country_code)
            .ok_or_else(|| DbError::Query("invalid business-unit country".into()))?;
        let profile = candidates::effective_profile(country, None);
        let validity_months = talent_pool_months(country, residence, self.privacy_profile);
        let mut granted = Vec::new();
        for pending in &submission.pending {
            let Some(current) = current_notice(&profile, pending) else {
                continue;
            };
            let latest =
                repo::privacy_consents::latest(tx, unit, candidate, pending.purpose).await?;
            let occurred_at = next_occurred_at(latest.map(|row| row.occurred_at), now);
            let record = ConsentRecord {
                id: ConsentId::new(),
                business_unit_id: unit,
                candidate_id: candidate,
                purpose: pending.purpose,
                action: ConsentAction::Granted,
                notice: NoticeIdentity {
                    pack: current.pack().as_str().to_owned(),
                    version: current.version(),
                    locale: current.locale(),
                    sha256: current.sha256_hex(),
                },
                source: ConsentSource::ApplicationForm,
                evidence_message_id: Some(proven.evidence_message_id.clone()),
                expires_at: grant_expiry(pending.purpose, occurred_at, validity_months),
                occurred_at,
            };
            repo::privacy_consents::append(tx, &record).await?;
            self.audit(
                tx,
                unit,
                candidate,
                AuditEvent::ConsentGrantedByConfirmation {
                    purpose: pending.purpose,
                    consent_id: record.id,
                    notice_version: record.notice.version,
                },
                occurred_at,
            )
            .await?;
            granted.push(pending.purpose);
        }
        Ok(granted)
    }

    async fn audit(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        candidate: CandidateId,
        event: AuditEvent,
        at: Timestamp,
    ) -> Result<(), DbError> {
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::Candidate(candidate),
                subject: Subject::Candidate(candidate),
                event,
                trace_id: self.trace_id.clone(),
                occurred_at: at,
            },
        )
        .await?;
        Ok(())
    }

    async fn audit_drop(
        &self,
        tx: &mut TenantTx,
        unit: BusinessUnitId,
        job: JobId,
        reason: &'static str,
        at: Timestamp,
    ) -> Result<(), DbError> {
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::Job(job),
                event: AuditEvent::ApplicationSubmissionDropped {
                    job_id: job,
                    reason,
                },
                trace_id: self.trace_id.clone(),
                occurred_at: at,
            },
        )
        .await?;
        Ok(())
    }

    /// The second transaction of a confirmation that found its job closed: nothing the person
    /// submitted is kept.
    async fn drop_for_closed_job(
        &self,
        proven: &Proven,
        id: ApplicationSubmissionId,
        job: JobId,
    ) -> Result<(), DbError> {
        let scope = TenantScope::new(proven.organization);
        let mut tx = TenantTx::begin_read_committed(self.pool, &scope).await?;
        let locked = sqlx::query(&tenant_sql(LOCK_SUBMISSIONS))
            .bind(proven.organization.as_uuid())
            .bind(&[id.as_uuid()][..])
            .fetch_optional(tx.conn())
            .await?;
        let unconfirmed = locked.is_some()
            && read_submission(&mut tx, proven, id)
                .await?
                .is_some_and(|submission| submission.confirmed.is_none());
        if unconfirmed {
            let now = self.clock.now();
            dispose::unconfirmed(&mut tx, id.as_uuid(), now).await?;
            self.audit_drop(&mut tx, proven.unit, job, "job_closed", now)
                .await?;
        }
        tx.commit().await
    }
}

/// The notice the box of `pending` showed, while it is still the current one.
fn current_notice<'a>(profile: &'a PrivacyProfile, pending: &PendingConsent) -> Option<&'a Notice> {
    let current = profile
        .notices
        .get(NoticeKind::Purpose(pending.purpose), pending.locale);
    (current.version() == pending.notice_version && current.sha256_hex() == pending.notice_sha256)
        .then_some(current)
}

/// Why the job takes no application, if it takes none. Read after the job's row is shared.
async fn refusal(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: &Job,
) -> Result<Option<ConfirmError>, DbError> {
    if !accepts_applications(job) {
        return Ok(Some(ConfirmError::JobState(job.status)));
    }
    let archived = repo::business_units::is_archived(tx, unit).await?;
    Ok(archived.then_some(ConfirmError::UnitArchived))
}

/// Writes the document of a confirmation, over the object of an identical file the candidate
/// already has; the new upload is then deleted.
async fn write_document(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    application: Option<ApplicationId>,
    upload: &SubmissionUpload,
    now: Timestamp,
) -> Result<(CandidateDocumentId, String), DbError> {
    let organization = tx.organization_id().as_uuid();
    let held: Option<String> = sqlx::query_scalar(&tenant_sql(SAME_FILE))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(&upload.sha256)
        .fetch_optional(tx.conn())
        .await?;
    let object_key = match held {
        Some(held) => {
            if held != upload.object_key {
                dispose::queue_object(tx, &upload.object_key, now).await?;
            }
            held
        }
        None => upload.object_key.clone(),
    };
    let id = CandidateDocumentId::new();
    record_query(INSERT_DOCUMENT);
    sqlx::query(INSERT_DOCUMENT)
        .bind(organization)
        .bind(id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(application.map(ApplicationId::as_uuid))
        .bind(&object_key)
        .bind(upload.content_kind.as_str())
        .bind(i64::try_from(upload.size_bytes).unwrap_or(i64::MAX))
        .bind(&upload.sha256)
        .bind(upload.file_name.as_deref())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok((id, object_key))
}

/// The submitted fields that differ from the candidate's stored ones.
fn mismatch(submission: &Submission, candidate: &Candidate) -> Vec<IdentityField> {
    let submitted_tax_id = submission.tax_id.as_deref().and_then(Digest::from_bytes);
    let contact = &submission.contact;
    identity_mismatch(
        IdentityValues {
            full_name: &contact.full_name,
            email: contact.email.as_deref(),
            phone: contact.phone.as_deref(),
            linkedin_url: contact.linkedin_url.as_deref(),
            tax_id: submitted_tax_id.as_ref(),
        },
        IdentityValues {
            full_name: candidate.full_name.as_deref().unwrap_or_default(),
            email: candidate.email.as_deref(),
            phone: candidate.phone.as_deref(),
            linkedin_url: candidate.linkedin_url.as_deref(),
            tax_id: candidate.tax_id.as_ref().map(|tax_id| &tax_id.digest),
        },
    )
}

/// What was found under the locks.
struct Found {
    id: ApplicationSubmissionId,
    submission: Submission,
    holder: Option<CandidateId>,
    /// The holder's application to the job: its ID and source.
    application: Option<(Uuid, String)>,
    now: Timestamp,
}

/// The submission a confirmation has written its candidate and document for.
struct Confirmed<'a> {
    id: ApplicationSubmissionId,
    submission: &'a Submission,
    candidate: &'a Candidate,
    created: bool,
    document: CandidateDocumentId,
    object_key: &'a str,
    /// The application and what the submission did to it; `None` for the talent pool.
    application: Option<(ApplicationId, SubmissionKind)>,
    now: Timestamp,
}

/// Commits what a confirmation wrote, when it must be kept.
async fn settle(tx: TenantTx, outcome: Result<Confirmation, Stop>) -> Result<Confirmation, Stop> {
    match outcome {
        Ok(confirmation) => {
            tx.commit().await?;
            Ok(confirmation)
        }
        Err(Stop::Dropped(error)) => {
            tx.commit().await?;
            Err(Stop::Dropped(error))
        }
        Err(stop) => Err(stop),
    }
}

fn via(method: Method) -> ConfirmedVia {
    match method {
        Method::EmailLink => ConfirmedVia::EmailLink,
        Method::PhoneCode { .. } => ConfirmedVia::PhoneCode,
    }
}

/// The ticked purposes that were granted, or why a phone proof could not grant them.
struct Consent {
    granted: Vec<Purpose>,
    refused: Option<ConsentResult>,
}

impl Consent {
    fn into_confirmation(self, confirmed_at: Timestamp) -> Confirmation {
        let mut confirmation = confirmation(confirmed_at, self.granted);
        if let Some(refused) = self.refused {
            confirmation.consent = refused;
        }
        confirmation
    }
}

fn confirmation(confirmed_at: Timestamp, granted: Vec<Purpose>) -> Confirmation {
    Confirmation {
        confirmed_at,
        consent: if granted.is_empty() {
            ConsentResult::NoneTicked
        } else {
            ConsentResult::Granted
        },
        granted,
    }
}

/// The answer of an earlier confirmation, from the ledger rows it wrote.
async fn replay(
    tx: &mut TenantTx,
    candidate: CandidateId,
    confirmed_at: Timestamp,
) -> Result<Confirmation, DbError> {
    let granted = granted_at(tx, candidate, micros(confirmed_at)).await?;
    Ok(confirmation(confirmed_at, granted))
}

/// The purposes the confirmation at `confirmed_at` (microseconds) granted, from the ledger rows
/// it wrote, in the order of [`Purpose::ALL`].
pub(super) async fn granted_at(
    tx: &mut TenantTx,
    candidate: CandidateId,
    confirmed_at: i64,
) -> Result<Vec<Purpose>, DbError> {
    let names: Vec<String> = sqlx::query_scalar(&tenant_sql(GRANTED_AT))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.as_uuid())
        .bind(confirmed_at)
        .fetch_all(tx.conn())
        .await?;
    Ok(Purpose::ALL
        .into_iter()
        .filter(|purpose| names.iter().any(|name| name == purpose.as_str()))
        .collect())
}

/// The months a talent-pool grant lasts. As in the portal, the pack of the candidate's country
/// counts too; the notices stay the unit's, which the form showed.
fn talent_pool_months(
    unit_country: CountryCode,
    candidate_country: Option<CountryCode>,
    profile: fn(CountryCode) -> PrivacyProfile,
) -> u32 {
    candidates::effective_profile_with(unit_country, candidate_country, profile)
        .talent_pool_validity_months
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::country_packs::CountryPackRegistry;

    /// Every pack holds 24 months today, so Brazil's is shortened here.
    fn shorter_in_brazil(country: CountryCode) -> PrivacyProfile {
        let mut profile = CountryPackRegistry::privacy_profile(country);
        if country.as_str() == "BR" {
            profile.talent_pool_validity_months = 6;
        }
        profile
    }

    #[test]
    fn the_shorter_talent_pool_validity_of_unit_and_candidate_country_wins() {
        let us = CountryCode::parse("US").unwrap();
        let br = CountryCode::parse("BR").unwrap();
        for (unit, candidate, months) in [
            (us, Some(br), 6),
            (br, Some(us), 6),
            (us, Some(us), 24),
            (us, None, 24),
        ] {
            assert_eq!(
                talent_pool_months(unit, candidate, shorter_in_brazil),
                months
            );
        }
    }
}
