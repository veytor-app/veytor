//! The intake transaction of a public application (career-site-and-fast-apply §7.6, step 4;
//! ADR 0014 A1). It writes the submission and takes over its upload. It reads and writes no
//! candidate, application, document, consent, or automation row.

use crate::spam::network::NetworkKey;
use std::net::IpAddr;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

mod tx;

use self::tx::{PublicIntakeTx, SubmissionRow};

use crate::auth::link_token::LinkToken;
use crate::candidates::identity::{Digest as KeyDigest, DigestKeys};
use crate::db::DbError;
use crate::fast_apply::confirmation_queue::QueuedConfirmation;
use crate::fast_apply::{
    ContactKeyKind, KnockoutAnswer, PendingConsent, ShownPrivacyNotice, SubmissionSource,
    SubmissionUpload, SubmittedContact,
};
use crate::identity::challenge::SubmissionCode;
use crate::ids::{ApplicationSubmissionId, BusinessUnitId, JobId, OrganizationId};
use crate::jobs::{DisqualifyingAnswer, accepts_applications};
use crate::tenancy::TenantTx;

/// Submissions stored per (organization, contact key, client IP) in one hour.
pub const KEY_AND_IP_LIMIT: i32 = 5;
/// Submissions stored per (organization, contact key) in one hour, from all IPs together.
pub const KEY_LIMIT: i32 = 20;

/// A validated application, its file already stored under the orphan row `orphan_id`.
/// Candidate PII: no `Debug`.
pub struct NewSubmission {
    pub id: ApplicationSubmissionId,
    pub business_unit_id: BusinessUnitId,
    /// None for a talent pool submission (career-builder-v2 §5.4).
    pub job_id: Option<JobId>,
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
    /// The job is not open, or the unit is archived.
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

/// Where a submission came from: its address, and the key of the network mark it gets. A test
/// that needs no mark passes the address alone.
#[derive(Clone, Copy)]
pub struct Sender<'a> {
    pub ip: IpAddr,
    pub network: Option<&'a NetworkKey>,
}

impl From<IpAddr> for Sender<'_> {
    fn from(ip: IpAddr) -> Self {
        Self { ip, network: None }
    }
}

/// Stores `new`, or drops it over a limit, in one transaction that ends the orphan's ownership
/// of the upload. A refusal that stores nothing also queues the object's deletion there.
pub async fn store(
    pool: &PgPool,
    keys: &DigestKeys,
    organization: OrganizationId,
    new: &NewSubmission,
    sender: impl Into<Sender<'_>>,
    public_origin: &str,
    now: Timestamp,
) -> Result<Outcome, IntakeError> {
    let sender = sender.into();
    let mut tx = PublicIntakeTx::begin(pool, organization).await?;
    tx.lock_cutoff(new.contact_key_kind, &new.contact_key_digest)
        .await?;
    let object_key = tx.lock_orphan(new.orphan_id).await?;
    if object_key.as_deref() != Some(new.upload.object_key.as_str()) {
        return Err(IntakeError::UploadLost);
    }
    let result = record(&mut tx, keys, new, sender, public_origin, now).await;
    match result {
        Ok(Outcome::Stored { .. }) => {}
        Ok(Outcome::Dropped)
        | Err(IntakeError::NotFound | IntakeError::FormChanged | IntakeError::AnswersInvalid) => {
            tx.discard_upload(&new.upload.object_key, now).await?;
        }
        Err(error) => return Err(error),
    }
    tx.remove_orphan(new.orphan_id).await?;
    tx.commit().await?;
    result
}

async fn record(
    tx: &mut PublicIntakeTx,
    keys: &DigestKeys,
    new: &NewSubmission,
    Sender { ip, network }: Sender<'_>,
    public_origin: &str,
    now: Timestamp,
) -> Result<Outcome, IntakeError> {
    let organization = tx.organization_id();
    let job = match new.job_id {
        Some(job_id) => Some(
            tx.job_for_share(new.business_unit_id, job_id)
                .await?
                .filter(accepts_applications)
                .ok_or(IntakeError::NotFound)?,
        ),
        None => None,
    };
    if tx.unit_archived(new.business_unit_id).await? {
        return Err(IntakeError::NotFound);
    }
    let questions = job
        .as_ref()
        .map_or(&[][..], |job| &job.content.knockout_questions[..]);
    if keys.form_revision(organization, questions) != new.form_revision {
        return Err(IntakeError::FormChanged);
    }
    let answers = answers(questions, &new.answers)?;

    if !tx.within_limits(new, ip, now).await? {
        match new.job_id {
            Some(job_id) => {
                tx.count_limit_drop(new.business_unit_id, job_id, now)
                    .await?;
                tx.audit_limit_drop(new.business_unit_id, job_id, now)
                    .await?;
            }
            // `job_intake_drops` counts per job, so these are only audited.
            None => {
                tx.audit_talent_pool_limit_drop(new.business_unit_id, now)
                    .await?;
            }
        }
        return Ok(Outcome::Dropped);
    }

    let flagged = answers.iter().any(|answer| answer.disqualifying);
    // A code that does not resolve is ignored: a broken link never blocks an application (§7.7).
    let referral = match (new.job_id, &new.referral_code) {
        (Some(job_id), Some(code)) => tx.referral(new.business_unit_id, job_id, code).await?,
        _ => None,
    };
    let (source, source_detail) = match referral {
        Some(_) => (SubmissionSource::Referral, None),
        None => (new.source, new.source_detail.as_deref()),
    };
    tx.insert_submission(&SubmissionRow {
        new,
        answers: &answers,
        flagged,
        source,
        source_detail,
        referral,
        now,
    })
    .await?;
    if let Some(network) = network {
        tx.mark_network(network, new.business_unit_id, new.id.as_uuid(), ip, now)
            .await?;
    }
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
        tx.queue_confirmation(keys, &email, now).await?;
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
            tx.issue_code(&request).await?
        }
        None => None,
    };
    Ok(Outcome::Stored { code })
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
