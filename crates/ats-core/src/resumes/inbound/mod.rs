//! Inbound email (resume matching spec §§5.3, 7.4; ADR 0016 A7): a mailed-in message becomes
//! `pending_review` resume documents of one candidate and a receipt, in the caller's transaction.
//! It never creates an application: a staff member's accept does that ([`review`]).

pub mod message;
pub mod review;

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use sqlx::Row;
use uuid::Uuid;

use self::message::{Inbound, VerifiedSender};
use super::hooks::Hooks;
use super::location::record_addresses;
use super::staff::{self, NewDocument, UploadError};
use super::{DocumentChannel, ReviewStatus};
use crate::candidates::identity::ProofKind;
use crate::candidates::{self, ValidCandidate};
use crate::country_packs::CountryCode;
use crate::country_packs::privacy::NoticeLocale;
use crate::db::DbError;
use crate::fast_apply::DocumentContentKind;
use crate::fast_apply::apply::clean_file_name;
use crate::fast_apply::confirmation::lock_key;
use crate::fast_apply::upload::Staged;
use crate::ids::{BusinessUnitId, CandidateId, InboundEmailReceiptId, JobId};
use crate::jobs::accepts_applications;
use crate::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::notice::{self, PhoneChannel};
use crate::repo::candidates::{Candidate, CreatedBy, WriteError};
use crate::repo::{self, micros, tenant_sql};
use crate::tenancy::TenantTx;

const HOUR: SignedDuration = SignedDuration::from_hours(1);

const HOLDER: &str = "SELECT id FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND email = $3
  AND anonymized_at IS NULL";

const RECEIPT: &str = "SELECT candidate_id, candidate_created, document_ids, content_digest
FROM inbound_email_receipts
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND message_digest = $3
  AND job_id IS NOT DISTINCT FROM $4";

const RECEIPT_DOCUMENTS: &str = "SELECT sender_key_digest, sha256 FROM candidate_documents
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)";

const CREATED_SINCE: &str = "SELECT count(*) AS created,
    (extract(epoch FROM min(created_at)) * 1000000)::bigint AS oldest
FROM inbound_email_receipts
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_created
  AND created_at > to_timestamp($3::float8 / 1000000)";

const INSERT_RECEIPT: &str = "INSERT INTO inbound_email_receipts
    (id, organization_id, business_unit_id, message_digest, job_id, sender_authentication,
     candidate_created, candidate_id, document_ids, created_by, created_at, content_digest)
VALUES ($3, $1, $2, $4, $5, $6::jsonb, $7, $8, $9, $10::jsonb,
    to_timestamp($11::float8 / 1000000), $12)";

/// Who posted a message, for which unit and destination, and when.
pub struct Delivery<'a> {
    pub unit: BusinessUnitId,
    /// The job the address is for.
    pub job: Option<JobId>,
    pub message: &'a Inbound,
    /// Set only for the unit's relay key.
    pub sender: Option<&'a VerifiedSender>,
    pub posted_by: CreatedBy,
    pub trace_id: Option<TraceId>,
}

/// The result of a message, new or received before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    pub candidate: CandidateId,
    pub created: bool,
    pub documents: Vec<Uuid>,
}

/// What the transaction did.
pub enum Outcome {
    /// Stored. `notice` is a new candidate's privacy notice to send after the commit.
    Stored {
        received: Received,
        notice: Option<Uuid>,
    },
    /// The receipt key was already received: nothing was written.
    Duplicate(Received),
}

#[derive(Debug, thiserror::Error)]
pub enum IntakeError {
    #[error("no such unit or job")]
    NotFound,
    #[error("the job does not accept applications")]
    JobState(crate::jobs::JobStatus),
    #[error("the job has no active pipeline stage")]
    PipelineNotReady,
    /// The unit's new candidates of the last hour are used up.
    #[error("too many new candidates")]
    RateLimited { retry_after: Duration },
    /// A different message holds the receipt key.
    #[error("another message was received under this Message-ID")]
    Collision,
    /// The same email was taken by a concurrent write: run the transaction again.
    #[error("the candidate was created concurrently")]
    Retry,
    #[error("the upload is no longer owned by this request")]
    Lost,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<sqlx::Error> for IntakeError {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Serializes the deliveries of one unit, so that concurrent ones see one rate limit and one
/// receipt key (ADR 0016 A7). Held until the transaction ends.
async fn lock_unit(tx: &mut TenantTx, unit: BusinessUnitId) -> Result<(), DbError> {
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.inbound-email.v1\0");
    hasher.update(tx.organization_id().as_uuid());
    hasher.update(unit.as_uuid());
    let hash: [u8; 32] = hasher.finalize().into();
    let mut key = [0; 8];
    key.copy_from_slice(&hash[..8]);
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(key))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// What a receipt keeps of its message's sender and files, to tell a retry from another message
/// after its documents are gone. It holds the keyed digest of the sender, so without the key it
/// matches no file.
fn content_digest(sender: &[u8], message: &Inbound) -> [u8; 32] {
    let mut files: Vec<[u8; 32]> = message
        .attachments
        .iter()
        .map(|attachment| Sha256::digest(&attachment.bytes).into())
        .collect();
    files.sort_unstable();
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.inbound-content.v1\0");
    for field in std::iter::once(sender).chain(files.iter().map(<[u8; 32]>::as_slice)) {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field);
    }
    hasher.finalize().into()
}

/// The earlier result of the delivery's receipt key. A message that differs from the stored one
/// in its sender or files is a [`IntakeError::Collision`], so it is not taken for a retry and
/// lost: the sender chooses the `Message-ID`.
async fn replay(
    tx: &mut TenantTx,
    hooks: Hooks<'_>,
    delivery: &Delivery<'_>,
) -> Result<Option<Received>, IntakeError> {
    let organization = tx.organization_id();
    let Some(row) = sqlx::query(&tenant_sql(RECEIPT))
        .bind(organization.as_uuid())
        .bind(delivery.unit.as_uuid())
        .bind(&delivery.message.message_digest[..])
        .bind(delivery.job.map(JobId::as_uuid))
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    let received = Received {
        candidate: CandidateId::from_uuid(row.try_get("candidate_id")?),
        created: row.try_get("candidate_created")?,
        documents: row.try_get("document_ids")?,
    };
    let sender =
        hooks
            .keys
            .proof_key_digest(organization, ProofKind::Email, &delivery.message.email);
    if let Some(kept) = row.try_get::<Option<Vec<u8>>, _>("content_digest")? {
        return if kept == content_digest(sender.as_bytes(), delivery.message) {
            Ok(Some(received))
        } else {
            Err(IntakeError::Collision)
        };
    }
    // A receipt without a digest: a rejected document is gone, so only the documents still
    // stored are compared.
    let stored = sqlx::query(&tenant_sql(RECEIPT_DOCUMENTS))
        .bind(organization.as_uuid())
        .bind(delivery.unit.as_uuid())
        .bind(&received.documents)
        .fetch_all(tx.conn())
        .await?;
    let mut files: Vec<String> = delivery
        .message
        .attachments
        .iter()
        .map(|attachment| hex::encode(Sha256::digest(&attachment.bytes)))
        .collect();
    for document in &stored {
        let digest: Vec<u8> = document.try_get("sender_key_digest")?;
        let sha256: String = document.try_get("sha256")?;
        let Some(found) = files.iter().position(|file| *file == sha256) else {
            return Err(IntakeError::Collision);
        };
        files.swap_remove(found);
        if digest[..] != sender.as_bytes()[..] {
            return Err(IntakeError::Collision);
        }
    }
    if stored.len() == received.documents.len() && !files.is_empty() {
        return Err(IntakeError::Collision);
    }
    Ok(Some(received))
}

async fn check_job(tx: &mut TenantTx, delivery: &Delivery<'_>) -> Result<(), IntakeError> {
    let Some(job) = delivery.job else {
        return Ok(());
    };
    let found = repo::jobs::get_for_share(tx, delivery.unit, job)
        .await?
        .ok_or(IntakeError::NotFound)?;
    if !accepts_applications(&found) {
        return Err(IntakeError::JobState(found.status));
    }
    repo::applications::first_active_stage(tx, delivery.unit, job)
        .await?
        .ok_or(IntakeError::PipelineNotReady)?;
    Ok(())
}

async fn check_rate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    per_hour: u32,
    now: Timestamp,
) -> Result<(), IntakeError> {
    let since = now.checked_sub(HOUR).unwrap_or(Timestamp::MIN);
    let row = sqlx::query(&tenant_sql(CREATED_SINCE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(micros(since))
        .fetch_one(tx.conn())
        .await?;
    if row.try_get::<i64, _>("created")? < i64::from(per_hour) {
        return Ok(());
    }
    let oldest = row
        .try_get::<Option<i64>, _>("oldest")?
        .map_or(now, repo::from_micros);
    let wait = oldest
        .checked_add(HOUR)
        .map_or(HOUR, |free| free.duration_since(now));
    Err(IntakeError::RateLimited {
        retry_after: Duration::from_secs(u64::try_from(wait.as_secs()).unwrap_or(0).max(1)),
    })
}

/// What the message would be refused for, before its files are stored: an earlier receipt, the
/// job, and the rate limit. [`receive`] checks all of it again under the locks.
pub async fn preflight(
    tx: &mut TenantTx,
    hooks: Hooks<'_>,
    delivery: &Delivery<'_>,
    per_hour: u32,
    now: Timestamp,
) -> Result<Option<Received>, IntakeError> {
    if let Some(received) = replay(tx, hooks, delivery).await? {
        return Ok(Some(received));
    }
    check_job(tx, delivery).await?;
    let holder: Option<Uuid> = sqlx::query_scalar(&tenant_sql(HOLDER))
        .bind(tx.organization_id().as_uuid())
        .bind(delivery.unit.as_uuid())
        .bind(&delivery.message.email)
        .fetch_optional(tx.conn())
        .await?;
    if holder.is_none() {
        check_rate(tx, delivery.unit, per_hour, now).await?;
    }
    Ok(None)
}

/// What [`receive`] needs besides the delivery.
pub struct Intake<'a> {
    pub hooks: Hooks<'a>,
    /// New candidates the unit may get from inbound email in one rolling hour.
    pub per_hour: u32,
    pub phone_channel: PhoneChannel,
    pub public_origin: Option<&'a str>,
}

/// Stores the message's identity, documents and receipt. `staged` holds one stored object for
/// each attachment, in order. The caller owns a guarded `READ COMMITTED` transaction.
pub async fn receive(
    tx: &mut TenantTx,
    intake: &Intake<'_>,
    delivery: &Delivery<'_>,
    staged: &[Staged],
    now: Timestamp,
) -> Result<Outcome, IntakeError> {
    lock_unit(tx, delivery.unit).await?;
    if let Some(received) = replay(tx, intake.hooks, delivery).await? {
        return Ok(Outcome::Duplicate(received));
    }
    let organization = tx.organization_id();
    let unit = delivery.unit;
    let email_digest =
        intake
            .hooks
            .keys
            .proof_key_digest(organization, ProofKind::Email, &delivery.message.email);
    lock_key(tx, &email_digest.to_array()).await?;
    let holder: Option<Uuid> = sqlx::query_scalar(&tenant_sql(HOLDER))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(&delivery.message.email)
        .fetch_optional(tx.conn())
        .await?;
    // The candidate's row, or the unit's for a new candidate, before the job's (ADR 0008 §3).
    let existing = match holder {
        Some(id) => {
            let candidate = repo::candidates::get_for_update(tx, unit, CandidateId::from_uuid(id))
                .await?
                .filter(|candidate| {
                    candidate.anonymized_at.is_none()
                        && candidate.email.as_deref() == Some(&delivery.message.email)
                })
                .ok_or(IntakeError::Retry)?;
            Some(candidate)
        }
        None => None,
    };
    let retention = match existing {
        Some(_) => None,
        None => repo::business_units::retention_for_share(tx, unit).await?,
    };
    check_job(tx, delivery).await?;
    let (candidate, notice) = match existing {
        Some(candidate) => (candidate.id, None),
        None => {
            let retention = retention.ok_or(IntakeError::NotFound)?;
            check_rate(tx, unit, intake.per_hour, now).await?;
            create_candidate(tx, intake, delivery, retention, now).await?
        }
    };
    let created = holder.is_none();

    let mut documents = Vec::new();
    for (attachment, staged) in delivery.message.attachments.iter().zip(staged) {
        let content_kind = DocumentContentKind::parse(attachment.kind.as_str())
            .ok_or_else(|| DbError::Query("an unknown content kind".into()))?;
        let file_name = attachment.file_name.as_deref().and_then(clean_file_name);
        let document = staff::add_document(
            tx,
            intake.hooks,
            &NewDocument {
                unit,
                candidate,
                application: None,
                channel: DocumentChannel::InboundEmail,
                review_status: ReviewStatus::PendingReview,
                sender_key_digest: Some(&email_digest.to_array()),
                orphan_id: staged.orphan_id,
                object_key: &staged.object_key,
                content_kind,
                size_bytes: i64::try_from(staged.object.size_bytes)
                    .map_err(|_| DbError::Query("invalid document size".into()))?,
                sha256: &staged.object.sha256,
                file_name: file_name.as_deref(),
            },
            now,
        )
        .await
        .map_err(|error| match error {
            UploadError::Lost => IntakeError::Lost,
            UploadError::Db(error) => IntakeError::Db(error),
        })?;
        documents.push(document.id.as_uuid());
    }
    record_addresses(tx, intake.hooks.keys, unit, candidate).await?;

    let receipt = InboundEmailReceiptId::new();
    let sender = delivery
        .sender
        .map(serde_json::to_value)
        .transpose()
        .map_err(|_| DbError::Query("a sender does not serialize".into()))?;
    sqlx::query(INSERT_RECEIPT)
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(receipt.as_uuid())
        .bind(&delivery.message.message_digest[..])
        .bind(delivery.job.map(JobId::as_uuid))
        .bind(sender.as_ref().map(Value::to_string))
        .bind(created)
        .bind(candidate.as_uuid())
        .bind(&documents)
        .bind(delivery.posted_by.to_json())
        .bind(micros(now))
        .bind(&content_digest(email_digest.as_bytes(), delivery.message)[..])
        .execute(tx.conn())
        .await?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: delivery.posted_by.actor(),
            subject: Subject::Candidate(candidate),
            event: AuditEvent::InboundEmailReceived {
                receipt_id: receipt.as_uuid(),
                job_id: delivery.job,
                document_ids: documents.clone(),
                relay_verified: delivery.sender.is_some(),
            },
            trace_id: delivery.trace_id.clone(),
            occurred_at: now,
        },
    )
    .await?;
    Ok(Outcome::Stored {
        received: Received {
            candidate,
            created,
            documents,
        },
        notice,
    })
}

/// A candidate with the email key only, who is owed the privacy notice.
async fn create_candidate(
    tx: &mut TenantTx,
    intake: &Intake<'_>,
    delivery: &Delivery<'_>,
    (unit_country, unit_days): (String, Option<u32>),
    now: Timestamp,
) -> Result<(CandidateId, Option<Uuid>), IntakeError> {
    let unit = delivery.unit;
    let unit_country = CountryCode::parse(&unit_country)
        .ok_or_else(|| DbError::Query("invalid business-unit country".into()))?;
    let profile = candidates::effective_profile(unit_country, None);
    let retention =
        candidates::retention_until(now, candidates::retention_days(&profile, unit_days));
    let id = CandidateId::new();
    let new = ValidCandidate {
        full_name: delivery.message.display_name.clone(),
        email: Some(delivery.message.email.clone()),
        phone: None,
        tax_id: None,
        linkedin_url: None,
        country: None,
        postal_code: None,
        locale: NoticeLocale::EnUs,
    };
    let candidate: Candidate = repo::candidates::create(
        tx,
        intake.hooks.keys,
        unit,
        id,
        &new,
        delivery.posted_by,
        now,
        retention,
    )
    .await
    .map_err(|error| match error {
        WriteError::KeyHeld(_) => IntakeError::Retry,
        WriteError::Database(error) => IntakeError::Db(error),
    })?;
    let actor = delivery.posted_by.actor();
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::CandidateCreated,
            trace_id: delivery.trace_id.clone(),
            occurred_at: now,
        },
    )
    .await?;
    let notice = notice::on_created(
        tx,
        intake.hooks.keys,
        unit,
        candidate.id,
        candidate.email.as_deref(),
        intake.phone_channel,
        intake.public_origin,
        &notice::AuditContext {
            actor,
            trace_id: delivery.trace_id.clone(),
        },
        now,
    )
    .await?;
    Ok((candidate.id, notice))
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;
    use crate::storage::ContentKind;
    use message::Attachment;

    #[test]
    fn the_content_digest_of_a_receipt_is_fixed() {
        let message = Inbound {
            message_digest: [0; 32],
            email: String::new(),
            display_name: String::new(),
            attachments: vec![Attachment {
                bytes: b"abc".to_vec(),
                kind: ContentKind::Pdf,
                file_name: None,
            }],
        };
        assert_eq!(
            hex::encode(content_digest(b"sender", &message)),
            "17af8541b128706c8193f8a820f1bda9fcc66996faeaad305746dd9956640aba"
        );
    }
}
