//! The intake transaction of a public application (career-site-and-fast-apply §7.6, step 4;
//! ADR 0014 A1). It writes the submission and takes over its upload. It reads and writes no
//! candidate, application, document, consent, or automation row.

use std::net::IpAddr;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::link_token::LinkToken;
use crate::auth::password_reset::{take_window, window_start};
use crate::auth::throttle::ip_key;
use crate::candidates::identity::{Digest as KeyDigest, DigestKeys};
use crate::db::DbError;
use crate::fast_apply::confirmation_queue::{self, QueuedConfirmation};
use crate::fast_apply::{
    ContactKeyKind, IntakeDropReason, KnockoutAnswer, PendingConsent, ShownPrivacyNotice,
    SubmissionSource, SubmissionUpload, SubmittedContact,
};
use crate::identity::challenge::{self, SubmissionCode};
use crate::ids::ReferralLinkId;
use crate::ids::{ApplicationSubmissionId, BusinessUnitId, JobId, OrganizationId};
use crate::jobs::{DisqualifyingAnswer, accepts_applications};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::referrals;
use crate::repo::object_deletions::{self, DeletionReason, Due, NewDeletion};
use crate::repo::{self, jobs, micros, record_query, tenant_sql};
use crate::storage::ObjectKey;
use crate::tenancy::{TenantScope, TenantTx};

/// Submissions stored per (organization, contact key, client IP) in one hour.
pub const KEY_AND_IP_LIMIT: i32 = 5;
/// Submissions stored per (organization, contact key) in one hour, from all IPs together.
pub const KEY_LIMIT: i32 = 20;

/// A validated application, its file already stored under the orphan row `orphan_id`.
/// Candidate PII: no `Debug`.
pub struct NewSubmission {
    pub id: ApplicationSubmissionId,
    pub business_unit_id: BusinessUnitId,
    pub job_id: JobId,
    pub orphan_id: Uuid,
    pub reference: String,
    pub contact_key_kind: ContactKeyKind,
    pub contact_key_digest: [u8; 32],
    pub submitted_contact: SubmittedContact,
    pub tax_id: Option<(String, [u8; 32])>,
    pub upload: SubmissionUpload,
    /// The hash of the phone submission's confirmation token.
    pub confirmation_token_sha256: Option<String>,
    /// The token of a phone submission's code request: it names the challenge, when one is stored.
    pub challenge_token: Option<LinkToken>,
    /// The revision of the form the applicant read.
    pub form_revision: String,
    /// One answer per knockout question of that form.
    pub answers: Vec<(Uuid, DisqualifyingAnswer)>,
    pub privacy_notice: ShownPrivacyNotice,
    /// The attribution the page's `utm_source` gives, which a valid referral code replaces.
    pub source: SubmissionSource,
    pub source_detail: Option<String>,
    /// The `ref` code of the job page's URL, as sent.
    pub referral_code: Option<String>,
    pub pending_consents: Vec<PendingConsent>,
}

/// What happened to a submission that is answered `202`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Stored {
        /// The code challenge to send, for a phone submission whose request passed.
        code: Option<Uuid>,
    },
    /// Over an intake limit: only the drop is counted.
    Dropped,
}

#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    /// The job is not open.
    #[error("the job was not found")]
    NotFound,
    #[error("the application form changed")]
    FormChanged,
    /// Not exactly one answer per question.
    #[error("the knockout answers do not match the questions")]
    AnswersInvalid,
    /// The sweep took the upload: nothing may reference it.
    #[error("the upload is no longer owned by this request")]
    UploadLost,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for IntakeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

const LOCK_ORPHAN: &str = "SELECT object_key FROM upload_orphans
WHERE /*tenant*/organization_id = $1 AND id = $2
FOR UPDATE";

const REMOVE_ORPHAN: &str = "DELETE FROM upload_orphans
WHERE /*tenant*/organization_id = $1 AND id = $2";

const INSERT: &str = "INSERT INTO application_submissions
    (id, organization_id, business_unit_id, job_id, reference, contact_key_kind,
     contact_key_digest, submitted_contact, tax_id_kind, tax_id_digest, upload,
     confirmation_token_sha256, knockout_answers, knockout_flagged, privacy_notice,
     form_revision, source, source_detail, pending_consents, created_at, referral_link_id)
VALUES ($2, $1, $3, $4, $5, $6, $7, $8::jsonb, $9, $10, $11::jsonb, $12, $13::jsonb, $14,
    $15::jsonb, $16, $17, $18, $19::jsonb, to_timestamp($20::float8 / 1000000), $21)";

/// The advisory lock that orders intake against erasure of one contact key (§5.7, **Intake
/// cutoff for erasure**). Take it before any row lock.
pub(crate) async fn lock_cutoff(
    tx: &mut TenantTx,
    kind: ContactKeyKind,
    digest: &[u8; 32],
) -> Result<(), DbError> {
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.intake-cutoff.v1\0");
    hasher.update(tx.organization_id().as_uuid());
    hasher.update(kind.as_str());
    hasher.update(b"\0");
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

/// Stores `new`, or drops it over a limit, in one transaction that ends the orphan's ownership
/// of the upload. A refusal that stores nothing also queues the object's deletion there.
pub async fn store(
    pool: &PgPool,
    keys: &DigestKeys,
    organization: OrganizationId,
    new: &NewSubmission,
    ip: IpAddr,
    public_origin: &str,
    now: Timestamp,
) -> Result<Outcome, IntakeError> {
    let scope = TenantScope::new(organization);
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    lock_cutoff(&mut tx, new.contact_key_kind, &new.contact_key_digest).await?;
    let object_key: Option<String> = sqlx::query_scalar(&tenant_sql(LOCK_ORPHAN))
        .bind(organization.as_uuid())
        .bind(new.orphan_id)
        .fetch_optional(tx.conn())
        .await?;
    if object_key.as_deref() != Some(new.upload.object_key.as_str()) {
        return Err(IntakeError::UploadLost);
    }
    let result = record(&mut tx, keys, new, ip, public_origin, now).await;
    match result {
        Ok(Outcome::Stored { .. }) => {}
        Ok(Outcome::Dropped)
        | Err(IntakeError::NotFound | IntakeError::FormChanged | IntakeError::AnswersInvalid) => {
            discard(&mut tx, new, now).await?;
        }
        Err(error) => return Err(error),
    }
    sqlx::query(&tenant_sql(REMOVE_ORPHAN))
        .bind(organization.as_uuid())
        .bind(new.orphan_id)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    result
}

/// Queues the deletion of the upload that no submission will reference.
async fn discard(
    tx: &mut TenantTx,
    new: &NewSubmission,
    now: Timestamp,
) -> Result<(), IntakeError> {
    let object_key = ObjectKey::parse(&new.upload.object_key)
        .map_err(|_| DbError::Query("upload_orphans holds an invalid object key".into()))?;
    let deletion = NewDeletion {
        object_key: &object_key,
        reason: DeletionReason::Disposed,
        erasure_request_id: None,
        due: Due::AtOnce,
    };
    object_deletions::schedule(tx, &deletion, now)
        .await
        .map_err(|error| DbError::Query(error.to_string().into()))?;
    Ok(())
}

async fn record(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    new: &NewSubmission,
    ip: IpAddr,
    public_origin: &str,
    now: Timestamp,
) -> Result<Outcome, IntakeError> {
    let organization = tx.organization_id();
    let job = jobs::get_for_share(tx, new.business_unit_id, new.job_id)
        .await?
        .filter(accepts_applications)
        .ok_or(IntakeError::NotFound)?;
    let questions = &job.content.knockout_questions;
    if keys.form_revision(organization, questions) != new.form_revision {
        return Err(IntakeError::FormChanged);
    }
    let answers = answers(questions, &new.answers)?;

    if !within_limits(tx, new, ip, now).await? {
        super::count_drop(
            tx,
            new.business_unit_id,
            new.job_id,
            IntakeDropReason::Limit,
            now,
        )
        .await?;
        repo::audit_logs::append(
            tx,
            &NewAuditEntry {
                business_unit_id: Some(new.business_unit_id),
                actor: Actor::System,
                subject: Subject::Job(new.job_id),
                event: AuditEvent::ApplicationSubmissionDropped {
                    job_id: new.job_id,
                    reason: IntakeDropReason::Limit.as_str(),
                },
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
        return Ok(Outcome::Dropped);
    }

    let flagged = answers.iter().any(|answer| answer.disqualifying);
    // A code that does not resolve is ignored: a broken link never blocks an application (§7.7).
    let referral = match &new.referral_code {
        Some(code) => referrals::resolve(tx, new.business_unit_id, new.job_id, code).await?,
        None => None,
    };
    let (source, source_detail) = match referral {
        Some(_) => (SubmissionSource::Referral, None),
        None => (new.source, new.source_detail.as_deref()),
    };
    record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization.as_uuid())
        .bind(new.id.as_uuid())
        .bind(new.business_unit_id.as_uuid())
        .bind(new.job_id.as_uuid())
        .bind(&new.reference)
        .bind(new.contact_key_kind.as_str())
        .bind(&new.contact_key_digest[..])
        .bind(json(&new.submitted_contact)?)
        .bind(new.tax_id.as_ref().map(|(kind, _)| kind.as_str()))
        .bind(new.tax_id.as_ref().map(|(_, digest)| &digest[..]))
        .bind(json(&new.upload)?)
        .bind(new.confirmation_token_sha256.as_deref())
        .bind(json(&answers)?)
        .bind(flagged)
        .bind(json(&new.privacy_notice)?)
        .bind(&new.form_revision)
        .bind(source.as_str())
        .bind(source_detail)
        .bind(json(&new.pending_consents)?)
        .bind(micros(now))
        .bind(referral.map(ReferralLinkId::as_uuid))
        .execute(tx.conn())
        .await?;
    if new.contact_key_kind == ContactKeyKind::Email {
        let recipient =
            new.submitted_contact.email.as_deref().ok_or_else(|| {
                DbError::Query("an email submission holds no email address".into())
            })?;
        let email = QueuedConfirmation {
            submission_id: new.id,
            business_unit_id: new.business_unit_id,
            recipient,
            contact_key_digest: &new.contact_key_digest,
            locale: new.privacy_notice.locale,
            public_origin,
        };
        confirmation_queue::enqueue(tx, keys, &email, now).await?;
        return Ok(Outcome::Stored { code: None });
    }
    let code = match &new.challenge_token {
        Some(token) => {
            let digest = KeyDigest::from_bytes(&new.contact_key_digest)
                .ok_or_else(|| DbError::Query("a contact key digest is not 32 bytes".into()))?;
            let request = SubmissionCode {
                organization,
                digest: &digest,
                submission_id: new.id.as_uuid(),
                token,
                locale: new.privacy_notice.locale,
                now,
            };
            challenge::issue_submission_confirm(tx.conn(), &request).await?
        }
        None => None,
    };
    Ok(Outcome::Stored { code })
}

fn json(value: &impl serde::Serialize) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|_| DbError::Query("a JSON column did not encode".into()))
}

/// The stored answers, in the questions' order. Exactly one answer per question.
fn answers(
    questions: &[crate::jobs::KnockoutQuestion],
    given: &[(Uuid, DisqualifyingAnswer)],
) -> Result<Vec<KnockoutAnswer>, IntakeError> {
    if given.len() != questions.len() {
        return Err(IntakeError::AnswersInvalid);
    }
    questions
        .iter()
        .map(|question| {
            let (_, answer) = given
                .iter()
                .find(|(id, _)| *id == question.id)
                .ok_or(IntakeError::AnswersInvalid)?;
            Ok(KnockoutAnswer {
                question_id: question.id,
                question: question.question.clone(),
                answer: *answer,
                disqualifying: *answer == question.disqualifying_answer,
            })
        })
        .collect()
}

/// Takes one place under both limits, or neither: a dropped submission does not count.
async fn within_limits(
    tx: &mut TenantTx,
    new: &NewSubmission,
    ip: IpAddr,
    now: Timestamp,
) -> Result<bool, DbError> {
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.fast-apply.key.v1\0");
    hasher.update(tx.organization_id().as_uuid());
    hasher.update(new.contact_key_kind.as_str());
    hasher.update(b"\0");
    hasher.update(new.contact_key_digest);
    let per_key: [u8; 32] = hasher.clone().finalize().into();
    hasher.update(ip_key(ip));
    let per_key_and_ip: [u8; 32] = hasher.finalize().into();

    sqlx::query("SAVEPOINT intake_limits")
        .execute(tx.conn())
        .await?;
    let start = window_start(now);
    let within = take_window(tx.conn(), &per_key_and_ip, start, KEY_AND_IP_LIMIT).await?
        && take_window(tx.conn(), &per_key, start, KEY_LIMIT).await?;
    if !within {
        sqlx::query("ROLLBACK TO SAVEPOINT intake_limits")
            .execute(tx.conn())
            .await?;
    }
    Ok(within)
}
