//! The narrow transaction of the public intake (ADR 0014 A1; ADR 0021 A6).
//!
//! It is one `READ COMMITTED` tenant transaction with system access off. The [`TenantTx`] it
//! holds is private to this module, so the intake can do only what has a method here: it has no
//! way to read or write a candidate.

use std::net::IpAddr;

use jiff::Timestamp;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::{IntakeError, KEY_AND_IP_LIMIT, KEY_LIMIT, NewSubmission};
use crate::auth::password_reset::{take_window, window_start};
use crate::auth::throttle::ip_key;
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::fast_apply::confirmation_queue::{self, QueuedConfirmation};
use crate::fast_apply::{
    ContactKeyKind, IntakeDropReason, KnockoutAnswer, SubmissionSource, count_drop,
};
use crate::identity::challenge::{self, SubmissionCode};
use crate::ids::{BusinessUnitId, JobId, OrganizationId, ReferralLinkId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::referrals;
use crate::repo::jobs::Job;
use crate::repo::object_deletions::{self, DeletionReason, Due, NewDeletion};
use crate::repo::{self, business_units, jobs, micros, record_query, tenant_sql};
use crate::spam::network::NetworkKey;
use crate::storage::ObjectKey;
use crate::tenancy::{TenantScope, TenantTx};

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

/// What one submission row takes from the checks that came before it.
pub(super) struct SubmissionRow<'a> {
    pub new: &'a NewSubmission,
    pub answers: &'a [KnockoutAnswer],
    pub flagged: bool,
    pub source: SubmissionSource,
    pub source_detail: Option<&'a str>,
    pub referral: Option<ReferralLinkId>,
    pub now: Timestamp,
}

/// The submission's network mark (ADR 0021 A6): written here, never read.
const INSERT_NETWORK_MARK: &str = "INSERT INTO intake_network_marks
    (submission_id, organization_id, business_unit_id, network_bucket, created_at)
SELECT $2, $1, $3, $4, to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/$1::uuid IS NOT NULL";

pub(super) struct PublicIntakeTx {
    tx: TenantTx,
}

impl PublicIntakeTx {
    pub(super) async fn begin(
        pool: &PgPool,
        organization: OrganizationId,
    ) -> Result<Self, DbError> {
        let scope = TenantScope::new(organization);
        let tx = TenantTx::begin_read_committed(pool, &scope).await?;
        Ok(Self { tx })
    }

    pub(super) fn organization_id(&self) -> OrganizationId {
        self.tx.organization_id()
    }

    pub(super) async fn lock_cutoff(
        &mut self,
        kind: ContactKeyKind,
        digest: &[u8; 32],
    ) -> Result<(), DbError> {
        super::lock_cutoff(&mut self.tx, kind, digest).await
    }

    /// Locks the upload's orphan row and returns its object key.
    pub(super) async fn lock_orphan(&mut self, id: Uuid) -> Result<Option<String>, DbError> {
        Ok(sqlx::query_scalar(&tenant_sql(LOCK_ORPHAN))
            .bind(self.tx.organization_id().as_uuid())
            .bind(id)
            .fetch_optional(self.tx.conn())
            .await?)
    }

    pub(super) async fn remove_orphan(&mut self, id: Uuid) -> Result<(), DbError> {
        sqlx::query(&tenant_sql(REMOVE_ORPHAN))
            .bind(self.tx.organization_id().as_uuid())
            .bind(id)
            .execute(self.tx.conn())
            .await?;
        Ok(())
    }

    pub(super) async fn job_for_share(
        &mut self,
        unit: BusinessUnitId,
        job: JobId,
    ) -> Result<Option<Job>, DbError> {
        jobs::get_for_share(&mut self.tx, unit, job).await
    }

    /// Read after the job's row is shared.
    pub(super) async fn unit_archived(&mut self, unit: BusinessUnitId) -> Result<bool, DbError> {
        business_units::is_archived(&mut self.tx, unit).await
    }

    /// Writes the mark of the submission just stored, unless its address is unspecified.
    pub(super) async fn mark_network(
        &mut self,
        key: &NetworkKey,
        unit: BusinessUnitId,
        submission: Uuid,
        ip: IpAddr,
        now: Timestamp,
    ) -> Result<(), DbError> {
        let organization = self.tx.organization_id();
        let Some(bucket) = key.bucket(organization, unit, ip, now) else {
            return Ok(());
        };
        sqlx::query(&tenant_sql(INSERT_NETWORK_MARK))
            .bind(organization.as_uuid())
            .bind(submission)
            .bind(unit.as_uuid())
            .bind(bucket.as_bytes())
            .bind(micros(now))
            .execute(self.tx.conn())
            .await?;
        Ok(())
    }

    /// Takes one place under both limits, or neither: a dropped submission does not count.
    pub(super) async fn within_limits(
        &mut self,
        new: &NewSubmission,
        ip: IpAddr,
        now: Timestamp,
    ) -> Result<bool, DbError> {
        let mut hasher = Sha256::new();
        hasher.update(b"veytor.fast-apply.key.v1\0");
        hasher.update(self.tx.organization_id().as_uuid());
        hasher.update(new.contact_key_kind.as_str());
        hasher.update(b"\0");
        hasher.update(new.contact_key_digest);
        let per_key: [u8; 32] = hasher.clone().finalize().into();
        hasher.update(ip_key(ip));
        let per_key_and_ip: [u8; 32] = hasher.finalize().into();

        sqlx::query("SAVEPOINT intake_limits")
            .execute(self.tx.conn())
            .await?;
        let start = window_start(now);
        let within = take_window(self.tx.conn(), &per_key_and_ip, start, KEY_AND_IP_LIMIT).await?
            && take_window(self.tx.conn(), &per_key, start, KEY_LIMIT).await?;
        if !within {
            sqlx::query("ROLLBACK TO SAVEPOINT intake_limits")
                .execute(self.tx.conn())
                .await?;
        }
        Ok(within)
    }

    /// Counts one submission that a limit dropped.
    pub(super) async fn count_limit_drop(
        &mut self,
        unit: BusinessUnitId,
        job: JobId,
        now: Timestamp,
    ) -> Result<(), DbError> {
        count_drop(&mut self.tx, unit, job, IntakeDropReason::Limit, now).await
    }

    pub(super) async fn audit_limit_drop(
        &mut self,
        unit: BusinessUnitId,
        job: JobId,
        now: Timestamp,
    ) -> Result<(), DbError> {
        repo::audit_logs::append(
            &mut self.tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::Job(job),
                event: AuditEvent::ApplicationSubmissionDropped {
                    job_id: job,
                    reason: IntakeDropReason::Limit.as_str(),
                },
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
        Ok(())
    }

    pub(super) async fn audit_talent_pool_limit_drop(
        &mut self,
        unit: BusinessUnitId,
        now: Timestamp,
    ) -> Result<(), DbError> {
        repo::audit_logs::append(
            &mut self.tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::BusinessUnit(unit),
                event: AuditEvent::TalentPoolSubmissionDropped {
                    reason: IntakeDropReason::Limit.as_str(),
                },
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
        Ok(())
    }

    pub(super) async fn referral(
        &mut self,
        unit: BusinessUnitId,
        job: JobId,
        code: &str,
    ) -> Result<Option<ReferralLinkId>, DbError> {
        referrals::resolve(&mut self.tx, unit, job, code).await
    }

    pub(super) async fn insert_submission(
        &mut self,
        row: &SubmissionRow<'_>,
    ) -> Result<(), DbError> {
        let new = row.new;
        record_query(INSERT);
        sqlx::query(INSERT)
            .bind(self.tx.organization_id().as_uuid())
            .bind(new.id.as_uuid())
            .bind(new.business_unit_id.as_uuid())
            .bind(new.job_id.map(JobId::as_uuid))
            .bind(&new.reference)
            .bind(new.contact_key_kind.as_str())
            .bind(&new.contact_key_digest[..])
            .bind(json(&new.submitted_contact)?)
            .bind(new.tax_id.as_ref().map(|(kind, _)| kind.as_str()))
            .bind(new.tax_id.as_ref().map(|(_, digest)| &digest[..]))
            .bind(json(&new.upload)?)
            .bind(new.confirmation_token_sha256.as_deref())
            .bind(json(&row.answers)?)
            .bind(row.flagged)
            .bind(json(&new.privacy_notice)?)
            .bind(&new.form_revision)
            .bind(row.source.as_str())
            .bind(row.source_detail)
            .bind(json(&new.pending_consents)?)
            .bind(micros(row.now))
            .bind(row.referral.map(ReferralLinkId::as_uuid))
            .execute(self.tx.conn())
            .await?;
        Ok(())
    }

    pub(super) async fn queue_confirmation(
        &mut self,
        keys: &DigestKeys,
        email: &QueuedConfirmation<'_>,
        now: Timestamp,
    ) -> Result<(), DbError> {
        confirmation_queue::enqueue(&mut self.tx, keys, email, now).await
    }

    pub(super) async fn issue_code(
        &mut self,
        request: &SubmissionCode<'_>,
    ) -> Result<Option<Uuid>, DbError> {
        challenge::issue_submission_confirm(self.tx.conn(), request).await
    }

    /// Queues the deletion of the upload that no submission will reference.
    pub(super) async fn discard_upload(
        &mut self,
        object_key: &str,
        now: Timestamp,
    ) -> Result<(), IntakeError> {
        let object_key = ObjectKey::parse(object_key)
            .map_err(|_| DbError::Query("upload_orphans holds an invalid object key".into()))?;
        let deletion = NewDeletion {
            object_key: &object_key,
            reason: DeletionReason::Disposed,
            erasure_request_id: None,
            due: Due::AtOnce,
        };
        object_deletions::schedule(&mut self.tx, &deletion, now)
            .await
            .map_err(|error| DbError::Query(error.to_string().into()))?;
        Ok(())
    }

    pub(super) async fn commit(self) -> Result<(), DbError> {
        self.tx.commit().await
    }
}

fn json(value: &impl serde::Serialize) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|_| DbError::Query("a JSON column did not encode".into()))
}
