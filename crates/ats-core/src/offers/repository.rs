//! `job_offers` and `offer_approvals`, private to the offers module (ADR 0015 A1): no route or
//! worker writes these tables. Every query filters on the transaction's organization, and on the
//! business unit where the operation belongs to one (REL-01). Every status write names the status
//! it expects in its `WHERE` clause.

use jiff::Timestamp;
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, JobOfferId, JobOpeningId, UserId,
};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

use super::letter::Terms;
use super::{OfferStatus, Submitter};

/// One row of `job_offers`, as far as this slice reads it. Times are Unix microseconds.
#[derive(Clone, sqlx::FromRow)]
pub(super) struct Row {
    pub id: Uuid,
    pub business_unit_id: Uuid,
    pub job_id: Uuid,
    pub application_id: Uuid,
    pub candidate_id: Uuid,
    pub job_opening_id: Uuid,
    pub status: String,
    pub revision: i32,
    pub contract_type: String,
    pub start_date: Option<String>,
    pub currency: Option<String>,
    pub base_salary_cents: Option<i64>,
    pub salary_period: Option<String>,
    pub sign_on_bonus_cents: Option<i64>,
    pub variable_pay_target_cents: Option<i64>,
    pub additional_terms: Option<String>,
    pub letter_body: Option<String>,
    pub rendered_letter: Option<String>,
    pub terms_snapshot: Option<Json<Terms>>,
    pub letter_sha256: Option<Vec<u8>>,
    pub approver_user_ids: Vec<Uuid>,
    pub submitted_by: Option<Json<Submitter>>,
    pub submitted_at: Option<i64>,
    pub approved_at: Option<i64>,
    pub submitted_recipient_sha256: Option<String>,
    pub approved_recipient_sha256: Option<String>,
    pub expires_in_days: i16,
    pub sent_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub provenance_email_sha256: Option<String>,
    pub created_by: Json<serde_json::Value>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Row {
    pub fn status(&self) -> Result<OfferStatus, DbError> {
        OfferStatus::parse(&self.status)
            .ok_or_else(|| DbError::Query("job_offers.status holds an unknown value".into()))
    }
}

macro_rules! select {
    ($tail:literal) => {
        concat!(
            "SELECT id, business_unit_id, job_id, application_id, candidate_id, job_opening_id,
       status, revision, contract_type, start_date::text AS start_date, currency,
       base_salary_cents, salary_period, sign_on_bonus_cents, variable_pay_target_cents,
       additional_terms, letter_body, rendered_letter, terms_snapshot, letter_sha256,
       approver_user_ids, submitted_by,
       (extract(epoch FROM submitted_at) * 1000000)::bigint AS submitted_at,
       (extract(epoch FROM approved_at) * 1000000)::bigint AS approved_at,
       submitted_recipient_sha256, approved_recipient_sha256, expires_in_days,
       (extract(epoch FROM sent_at) * 1000000)::bigint AS sent_at,
       (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
       provenance_email_sha256, created_by,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at
FROM job_offers
WHERE /*tenant*/organization_id = $1 ",
            $tail
        )
    };
}

const GET: &str = select!("AND business_unit_id = $2 AND id = $3");
const GET_FOR_UPDATE: &str = select!("AND business_unit_id = $2 AND id = $3 FOR UPDATE");
const FOR_APPLICATION: &str =
    select!("AND business_unit_id = $2 AND application_id = $3 ORDER BY created_at DESC, id DESC");
const FOR_CANDIDATE_FOR_UPDATE: &str =
    select!("AND business_unit_id = $2 AND candidate_id = $3 ORDER BY id FOR UPDATE");
const FOR_CANDIDATE: &str =
    select!("AND business_unit_id = $2 AND candidate_id = $3 ORDER BY created_at, id");
const LIST: &str = select!(
    "AND business_unit_id = $2
  AND ($3::text IS NULL OR status = $3) AND ($4::uuid IS NULL OR job_id = $4)
  AND ($5::bigint IS NULL
       OR (updated_at, id) < (timestamptz 'epoch' + $5 * interval '1 microsecond', $6))
ORDER BY updated_at DESC, id DESC LIMIT $7"
);
/// Offers waiting for one user's decision, in the units `$3` (every unit when null).
const PENDING_FOR: &str = select!(
    "AND ($3::uuid[] IS NULL OR business_unit_id = ANY($3)) AND status = 'pending_approver'
  AND EXISTS (SELECT 1 FROM offer_approvals a
              WHERE a.organization_id = job_offers.organization_id AND a.offer_id = job_offers.id
                AND a.revision = job_offers.revision AND a.approver_user_id = $2
                AND a.decision IS NULL)
  AND ($4::bigint IS NULL
       OR (updated_at, id) < (timestamptz 'epoch' + $4 * interval '1 microsecond', $5))
ORDER BY updated_at DESC, id DESC LIMIT $6"
);

const LIVE_FOR_APPLICATION: &str = "\
SELECT id FROM job_offers
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
  AND status NOT IN ('declined', 'withdrawn')";

const HELD_BY_OFFER: &str = "\
SELECT application_id, id FROM job_offers
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = ANY($3)
  AND status IN ('pending_approver', 'approved', 'sent_to_candidate')
ORDER BY application_id";

const OPENING_HELD: &str = "\
SELECT EXISTS (SELECT 1 FROM job_offers
  WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
    AND ($4::uuid IS NULL OR job_opening_id = $4) AND id IS DISTINCT FROM $5
    AND status IN ('pending_approver', 'approved', 'sent_to_candidate'))";

const OPENINGS_REFERENCED: &str = "\
SELECT EXISTS (SELECT 1 FROM job_offers
  WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_opening_id = ANY($3))";

pub(super) async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobOfferId,
    lock: bool,
) -> Result<Option<Row>, DbError> {
    let organization_id = tx.organization_id();
    Ok(
        sqlx::query_as(&tenant_sql(if lock { GET_FOR_UPDATE } else { GET }))
            .bind(organization_id.as_uuid())
            .bind(unit.as_uuid())
            .bind(id.as_uuid())
            .fetch_optional(tx.conn())
            .await?,
    )
}

pub(super) async fn for_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<Vec<Row>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_as(&tenant_sql(FOR_APPLICATION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_all(tx.conn())
        .await?)
}

pub(super) async fn for_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    lock: bool,
) -> Result<Vec<Row>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_as(&tenant_sql(if lock {
        FOR_CANDIDATE_FOR_UPDATE
    } else {
        FOR_CANDIDATE
    }))
    .bind(organization_id.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .fetch_all(tx.conn())
    .await?)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    status: Option<OfferStatus>,
    job: Option<JobId>,
    after: Option<(i64, Uuid)>,
    limit: i64,
) -> Result<Vec<Row>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_as(&tenant_sql(LIST))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(status.map(OfferStatus::as_str))
        .bind(job.map(JobId::as_uuid))
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

pub(super) async fn pending_for(
    tx: &mut TenantTx,
    user: UserId,
    units: Option<Vec<Uuid>>,
    after: Option<(i64, Uuid)>,
    limit: i64,
) -> Result<Vec<Row>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_as(&tenant_sql(PENDING_FOR))
        .bind(organization_id.as_uuid())
        .bind(user.as_uuid())
        .bind(units)
        .bind(after.map(|(at, _)| at))
        .bind(after.map(|(_, id)| id))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

/// The application's offer that is neither declined nor withdrawn, if any.
pub(super) async fn live_of_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<Option<JobOfferId>, DbError> {
    let organization_id = tx.organization_id();
    let id: Option<Uuid> = sqlx::query_scalar(&tenant_sql(LIVE_FOR_APPLICATION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    Ok(id.map(JobOfferId::from_uuid))
}

const APPLICATION: &str = "\
SELECT job_id, candidate_id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const APPLICATION_FOR_SHARE: &str = "\
SELECT job_id, candidate_id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 FOR SHARE";

const APPLICATION_STAGE: &str = "\
SELECT s.category FROM applications a
JOIN pipeline_stages s ON s.organization_id = a.organization_id AND s.id = a.current_stage_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3";

/// The job and candidate of an application, which never change, locked `FOR SHARE` on request.
pub(super) async fn application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ApplicationId,
    lock: bool,
) -> Result<Option<(JobId, CandidateId)>, DbError> {
    let organization_id = tx.organization_id();
    let row: Option<(Uuid, Uuid)> = sqlx::query_as(&tenant_sql(if lock {
        APPLICATION_FOR_SHARE
    } else {
        APPLICATION
    }))
    .bind(organization_id.as_uuid())
    .bind(unit.as_uuid())
    .bind(id.as_uuid())
    .fetch_optional(tx.conn())
    .await?;
    Ok(row.map(|(job, candidate)| (JobId::from_uuid(job), CandidateId::from_uuid(candidate))))
}

/// Read in its own statement after the application's lock, so it sees a committed move.
pub(super) async fn application_stage_category(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ApplicationId,
) -> Result<String, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(APPLICATION_STAGE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// The offers that hold any of `applications` (spec §7.15).
pub(super) async fn holding(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<Vec<(ApplicationId, JobOfferId)>, DbError> {
    let organization_id = tx.organization_id();
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(&tenant_sql(HELD_BY_OFFER))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?;
    Ok(rows
        .into_iter()
        .map(|(application, offer)| {
            (
                ApplicationId::from_uuid(application),
                JobOfferId::from_uuid(offer),
            )
        })
        .collect())
}

/// Whether an offer other than `except` reserves `opening`, or any opening of `job`.
pub(super) async fn opening_held(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    opening: Option<JobOpeningId>,
    except: Option<JobOfferId>,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(OPENING_HELD))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(opening.map(JobOpeningId::as_uuid))
        .bind(except.map(JobOfferId::as_uuid))
        .fetch_one(tx.conn())
        .await?)
}

pub(super) async fn openings_referenced(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    openings: &[JobOpeningId],
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = openings.iter().map(|id| id.as_uuid()).collect();
    Ok(sqlx::query_scalar(&tenant_sql(OPENINGS_REFERENCED))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_one(tx.conn())
        .await?)
}

const INSERT: &str = "\
INSERT INTO job_offers
    (id, organization_id, business_unit_id, job_id, application_id, candidate_id, job_opening_id,
     contract_type, start_date, currency, base_salary_cents, salary_period, sign_on_bonus_cents,
     variable_pay_target_cents, additional_terms, letter_body, approver_user_ids,
     expires_in_days, created_by, created_at, updated_at)
VALUES ($4, $1, $2, $3, $5, $6, $7, $8, $9::date, $10, $11, $12, $13, $14, $15, $16, $17, $18,
        $19, timestamptz 'epoch' + $20 * interval '1 microsecond',
        timestamptz 'epoch' + $20 * interval '1 microsecond')";

const UPDATE_DRAFT: &str = "\
UPDATE job_offers
SET job_opening_id = $4, contract_type = $5, start_date = $6::date, currency = $7,
    base_salary_cents = $8, salary_period = $9, sign_on_bonus_cents = $10,
    variable_pay_target_cents = $11, additional_terms = $12, letter_body = $13,
    approver_user_ids = $14, expires_in_days = $15,
    updated_at = timestamptz 'epoch' + $16 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND status = 'draft'";

pub(super) async fn insert(tx: &mut TenantTx, row: &Row) -> Result<(), sqlx::Error> {
    let organization_id = tx.organization_id();
    sqlx::query(tenant_insert(INSERT))
        .bind(organization_id.as_uuid())
        .bind(row.business_unit_id)
        .bind(row.job_id)
        .bind(row.id)
        .bind(row.application_id)
        .bind(row.candidate_id)
        .bind(row.job_opening_id)
        .bind(&row.contract_type)
        .bind(&row.start_date)
        .bind(&row.currency)
        .bind(row.base_salary_cents)
        .bind(&row.salary_period)
        .bind(row.sign_on_bonus_cents)
        .bind(row.variable_pay_target_cents)
        .bind(&row.additional_terms)
        .bind(&row.letter_body)
        .bind(&row.approver_user_ids)
        .bind(row.expires_in_days)
        .bind(&row.created_by)
        .bind(row.created_at)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// An insert names its organization in the row, not in a filter.
fn tenant_insert(query: &'static str) -> &'static str {
    crate::repo::record_query(query);
    query
}

pub(super) async fn update_draft(tx: &mut TenantTx, row: &Row) -> Result<bool, sqlx::Error> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(UPDATE_DRAFT))
        .bind(organization_id.as_uuid())
        .bind(row.business_unit_id)
        .bind(row.id)
        .bind(row.job_opening_id)
        .bind(&row.contract_type)
        .bind(&row.start_date)
        .bind(&row.currency)
        .bind(row.base_salary_cents)
        .bind(&row.salary_period)
        .bind(row.sign_on_bonus_cents)
        .bind(row.variable_pay_target_cents)
        .bind(&row.additional_terms)
        .bind(&row.letter_body)
        .bind(&row.approver_user_ids)
        .bind(row.expires_in_days)
        .bind(row.updated_at)
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

const SUBMIT: &str = "\
UPDATE job_offers
SET status = 'pending_approver', revision = $5, rendered_letter = $6, terms_snapshot = $7,
    letter_sha256 = $8, submitted_recipient_sha256 = $9, submitted_by = $10,
    submitted_at = timestamptz 'epoch' + $11 * interval '1 microsecond',
    updated_at = timestamptz 'epoch' + $11 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND revision = $4
  AND status = 'draft'";

pub(super) struct Submission<'a> {
    pub revision: i32,
    pub rendered_letter: &'a str,
    pub terms: &'a Terms,
    pub letter_sha256: &'a [u8],
    pub recipient: &'a str,
    pub submitted_by: &'a Submitter,
}

pub(super) async fn submit(
    tx: &mut TenantTx,
    row: &Row,
    submission: Submission<'_>,
    at: Timestamp,
) -> Result<bool, sqlx::Error> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(SUBMIT))
        .bind(organization_id.as_uuid())
        .bind(row.business_unit_id)
        .bind(row.id)
        .bind(row.revision)
        .bind(submission.revision)
        .bind(submission.rendered_letter)
        .bind(Json(submission.terms))
        .bind(submission.letter_sha256)
        .bind(submission.recipient)
        .bind(Json(submission.submitted_by))
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

/// `pending_approver` or `approved` back to `draft`: everything frozen at submission is cleared.
const TO_DRAFT: &str = "\
UPDATE job_offers
SET status = 'draft', approved_at = NULL, rendered_letter = NULL, terms_snapshot = NULL,
    letter_sha256 = NULL, submitted_recipient_sha256 = NULL, approved_recipient_sha256 = NULL,
    updated_at = timestamptz 'epoch' + $6 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND revision = $4
  AND status = $5";

const APPROVE: &str = "\
UPDATE job_offers
SET status = 'approved',
    approved_at = timestamptz 'epoch' + $5 * interval '1 microsecond',
    approved_recipient_sha256 = submitted_recipient_sha256,
    updated_at = timestamptz 'epoch' + $5 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND revision = $4
  AND status = 'pending_approver'
  AND NOT EXISTS (SELECT 1 FROM offer_approvals a
                  WHERE a.organization_id = job_offers.organization_id
                    AND a.offer_id = job_offers.id AND a.revision = job_offers.revision
                    AND a.decision IS DISTINCT FROM 'approved')";

/// Withdraws a live offer. What was never sent loses its snapshot; what was sent keeps it.
const WITHDRAW: &str = "\
UPDATE job_offers
SET status = 'withdrawn', withdrawn_reason = $5,
    withdrawn_at = timestamptz 'epoch' + $6 * interval '1 microsecond',
    updated_at = timestamptz 'epoch' + $6 * interval '1 microsecond',
    approved_at = CASE WHEN sent_at IS NOT NULL THEN approved_at END,
    rendered_letter = CASE WHEN sent_at IS NOT NULL THEN rendered_letter END,
    terms_snapshot = CASE WHEN sent_at IS NOT NULL THEN terms_snapshot END,
    letter_sha256 = CASE WHEN sent_at IS NOT NULL THEN letter_sha256 END,
    submitted_recipient_sha256 =
        CASE WHEN sent_at IS NOT NULL THEN submitted_recipient_sha256 END,
    approved_recipient_sha256 = CASE WHEN sent_at IS NOT NULL THEN approved_recipient_sha256 END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND revision = $4
  AND status IN ('draft', 'pending_approver', 'approved', 'sent_to_candidate')";

/// The dispatch lock (spec §7.3): one statement, so no approval can be missing from what is sent.
const SEND: &str = "\
UPDATE job_offers
SET status = 'sent_to_candidate', link_version = 1, link_delivery = $5,
    recipient_email_sha256 = $6, provenance_email_sha256 = $6,
    recipient_authorized_by = $7, recipient_authorized_sha256 = $8,
    sent_at = timestamptz 'epoch' + $9 * interval '1 microsecond',
    expires_at = timestamptz 'epoch' + $9 * interval '1 microsecond'
                 + expires_in_days * interval '24 hours',
    updated_at = timestamptz 'epoch' + $9 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND revision = $4
  AND status = 'approved'
  AND cardinality(approver_user_ids) > 0
  AND cardinality(approver_user_ids) =
      (SELECT count(*) FROM offer_approvals a
       WHERE a.organization_id = job_offers.organization_id AND a.offer_id = job_offers.id
         AND a.revision = job_offers.revision AND a.decision = 'approved'
         AND a.approver_user_id = ANY(job_offers.approver_user_ids)
         AND a.letter_sha256 = job_offers.letter_sha256)
  AND NOT EXISTS (SELECT 1 FROM offer_approvals a
       WHERE a.organization_id = job_offers.organization_id AND a.offer_id = job_offers.id
         AND a.revision = job_offers.revision AND a.decision IS DISTINCT FROM 'approved')";

pub(super) async fn to_draft(
    tx: &mut TenantTx,
    row: &Row,
    from: OfferStatus,
    at: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(TO_DRAFT))
        .bind(organization_id.as_uuid())
        .bind(row.business_unit_id)
        .bind(row.id)
        .bind(row.revision)
        .bind(from.as_str())
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

/// Moves to `approved` only when every approval of the revision is in.
pub(super) async fn approve(tx: &mut TenantTx, row: &Row, at: Timestamp) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(APPROVE))
        .bind(organization_id.as_uuid())
        .bind(row.business_unit_id)
        .bind(row.id)
        .bind(row.revision)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

pub(super) async fn withdraw(
    tx: &mut TenantTx,
    row: &Row,
    reason: &'static str,
    at: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(WITHDRAW))
        .bind(organization_id.as_uuid())
        .bind(row.business_unit_id)
        .bind(row.id)
        .bind(row.revision)
        .bind(reason)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

pub(super) struct Dispatched<'a> {
    pub delivery: &'static str,
    pub recipient: &'a str,
    pub authorized_by: Option<UserId>,
}

pub(super) async fn send(
    tx: &mut TenantTx,
    row: &Row,
    dispatched: Dispatched<'_>,
    at: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(SEND))
        .bind(organization_id.as_uuid())
        .bind(row.business_unit_id)
        .bind(row.id)
        .bind(row.revision)
        .bind(dispatched.delivery)
        .bind(dispatched.recipient)
        .bind(dispatched.authorized_by.map(UserId::as_uuid))
        .bind(dispatched.authorized_by.map(|_| dispatched.recipient))
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

/// One approval row with its approver's name.
#[derive(Clone, sqlx::FromRow)]
pub(super) struct ApprovalRow {
    pub offer_id: Uuid,
    pub revision: i32,
    pub approver_user_id: Uuid,
    pub display_name: String,
    pub decision: Option<String>,
    pub decided_at: Option<i64>,
    pub comment: Option<String>,
    pub self_approved: bool,
}

const APPROVALS: &str = "\
SELECT a.offer_id, a.revision, a.approver_user_id, u.display_name, a.decision,
       (extract(epoch FROM a.decided_at) * 1000000)::bigint AS decided_at, a.comment,
       a.self_approved
FROM offer_approvals a
JOIN users u ON u.organization_id = a.organization_id AND u.id = a.approver_user_id
WHERE /*tenant*/a.organization_id = $1 AND a.offer_id = ANY($2)
ORDER BY a.offer_id, a.revision DESC, a.approver_user_id";

const INSERT_APPROVALS: &str = "\
INSERT INTO offer_approvals
    (id, organization_id, business_unit_id, offer_id, revision, approver_user_id, letter_sha256)
SELECT gen_random_uuid(), $1, $2, $3, $4, approver, $5 FROM unnest($6::uuid[]) AS approver";

/// Records one pending approver's decision. A row already decided is never rewritten.
const DECIDE: &str = "\
UPDATE offer_approvals
SET decision = $5, comment = $6, self_approved = $7,
    decided_at = timestamptz 'epoch' + $8 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND offer_id = $2 AND revision = $3
  AND approver_user_id = $4 AND decision IS NULL";

const SUPERSEDE: &str = "\
UPDATE offer_approvals
SET decision = 'superseded', decided_at = timestamptz 'epoch' + $3 * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND offer_id = $2 AND decision IS NULL";

pub(super) async fn approvals(
    tx: &mut TenantTx,
    offers: &[Uuid],
) -> Result<Vec<ApprovalRow>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_as(&tenant_sql(APPROVALS))
        .bind(organization_id.as_uuid())
        .bind(offers)
        .fetch_all(tx.conn())
        .await?)
}

pub(super) async fn insert_approvals(
    tx: &mut TenantTx,
    row: &Row,
    revision: i32,
    letter_sha256: &[u8],
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(tenant_insert(INSERT_APPROVALS))
        .bind(organization_id.as_uuid())
        .bind(row.business_unit_id)
        .bind(row.id)
        .bind(revision)
        .bind(letter_sha256)
        .bind(&row.approver_user_ids)
        .execute(tx.conn())
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn decide(
    tx: &mut TenantTx,
    row: &Row,
    approver: UserId,
    decision: &'static str,
    comment: Option<&str>,
    self_approved: bool,
    at: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(DECIDE))
        .bind(organization_id.as_uuid())
        .bind(row.id)
        .bind(row.revision)
        .bind(approver.as_uuid())
        .bind(decision)
        .bind(comment)
        .bind(self_approved)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

pub(super) async fn supersede(
    tx: &mut TenantTx,
    offer: Uuid,
    at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(SUPERSEDE))
        .bind(organization_id.as_uuid())
        .bind(offer)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Clears every personal field of the candidate's offers in the `UPDATE` that sets `erased_at`
/// (spec §7.13). An accepted offer keeps its pay and start date, the record of the contract.
const ERASE_OFFERS: &str = "\
UPDATE job_offers
SET erased_at = timestamptz 'epoch' + $4 * interval '1 microsecond',
    updated_at = timestamptz 'epoch' + $4 * interval '1 microsecond',
    letter_body = NULL, rendered_letter = NULL, terms_snapshot = NULL, additional_terms = NULL,
    letter_sha256 = NULL, signed_letter_sha256 = NULL, signature_name = NULL,
    signed_disclosure_locale = NULL, signature_ip = NULL, signature_user_agent = NULL,
    decline_note = NULL, recipient_email_sha256 = NULL, provenance_email_sha256 = NULL,
    answered_email_sha256 = NULL, submitted_recipient_sha256 = NULL,
    approved_recipient_sha256 = NULL, recipient_authorized_sha256 = NULL,
    base_salary_cents = CASE WHEN status = 'accepted' THEN base_salary_cents END,
    sign_on_bonus_cents = CASE WHEN status = 'accepted' THEN sign_on_bonus_cents END,
    variable_pay_target_cents =
        CASE WHEN status = 'accepted' THEN variable_pay_target_cents END,
    currency = CASE WHEN status = 'accepted' THEN currency END,
    salary_period = CASE WHEN status = 'accepted' THEN salary_period END,
    start_date = CASE WHEN status = 'accepted' THEN start_date END,
    decline_reason = CASE WHEN status = 'accepted' THEN decline_reason END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND erased_at IS NULL";

const ERASE_APPROVALS: &str = "\
UPDATE offer_approvals
SET erased_at = timestamptz 'epoch' + $4 * interval '1 microsecond',
    comment = NULL, letter_sha256 = NULL
WHERE /*tenant*/organization_id = $1 AND erased_at IS NULL AND offer_id IN
    (SELECT o.id FROM job_offers o
     WHERE o.organization_id = $1 AND o.business_unit_id = $2 AND o.candidate_id = $3)";

// The existence of an alert says that a document check failed, so no row of it stays.
const DELETE_ALERT_EMAILS: &str = "\
DELETE FROM offer_emails
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND kind = 'onboarding_document_alert' AND offer_id IN
    (SELECT o.id FROM job_offers o
     WHERE o.organization_id = $1 AND o.business_unit_id = $2 AND o.candidate_id = $3)";

// A delivery in flight keeps its status and claim: its fenced result write never sets a digest.
const ERASE_EMAILS: &str = "\
UPDATE offer_emails
SET recipient_email_sha256 = NULL,
    skip_reason = CASE WHEN status = 'pending' THEN 'candidate_erased' ELSE skip_reason END,
    completed_at = CASE WHEN status = 'pending'
        THEN timestamptz 'epoch' + $4 * interval '1 microsecond' ELSE completed_at END,
    status = CASE WHEN status = 'pending' THEN 'skipped' ELSE status END
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND offer_id IN
    (SELECT o.id FROM job_offers o
     WHERE o.organization_id = $1 AND o.business_unit_id = $2 AND o.candidate_id = $3)";

const ERASE_GRANTS: &str = "\
UPDATE link_share_grants SET binding_sha256 = NULL
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";

pub(super) async fn erase(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    at: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    for query in [
        ERASE_OFFERS,
        ERASE_APPROVALS,
        DELETE_ALERT_EMAILS,
        ERASE_EMAILS,
        ERASE_GRANTS,
    ] {
        sqlx::query(&tenant_sql(query))
            .bind(organization_id.as_uuid())
            .bind(unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(micros(at))
            .execute(tx.conn())
            .await?;
    }
    Ok(())
}

pub(super) fn timestamp(micros: Option<i64>) -> Option<Timestamp> {
    micros.map(from_micros)
}
