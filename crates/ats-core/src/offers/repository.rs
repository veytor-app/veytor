//! `job_offers` and `offer_approvals`, private to the offers module (ADR 0015 A1): no route or
//! worker writes these tables. Every query filters on the transaction's organization, and on the
//! business unit where the operation belongs to one (REL-01). Every status write names the status
//! it expects in its `WHERE` clause.

use jiff::Timestamp;
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, JobOfferId, JobOpeningId, OfferEmailId,
    UserId,
};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

use super::dispatch::{EmailKind, EmailStatus, SkipReason};
use super::letter::Terms;
use super::view::Delivery;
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
    pub link_version: i32,
    pub link_delivery: Option<String>,
    pub recipient_email_sha256: Option<String>,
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
       provenance_email_sha256, link_version, link_delivery, recipient_email_sha256, created_by,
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

const APPLICATION_FOR_UPDATE: &str = "\
SELECT id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 FOR UPDATE";

const APPLICATION_POSITION: &str = "\
SELECT current_stage_id, revision FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const HIRED_STAGE: &str = "\
SELECT id FROM pipeline_stages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND category = 'hired' AND archived_at IS NULL
ORDER BY position LIMIT 1";

const BUMP_REVISION: &str = "\
UPDATE applications SET revision = revision + 1
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const ANSWERS: &str = "\
SELECT id, status, (extract(epoch FROM answered_at) * 1000000)::bigint AS answered_at,
       signature_name, signed_letter_sha256, signed_disclosure_sha256, signed_disclosure_pack,
       signed_disclosure_version, signed_disclosure_locale, host(signature_ip) AS signature_ip,
       signature_user_agent, decline_reason, decline_note, answered_email_sha256, answer_proof,
       link_delivery
FROM job_offers
WHERE /*tenant*/organization_id = $1 AND id = ANY($2) AND answered_at IS NOT NULL";

const SHARE_GRANT: &str = "\
SELECT share_grant_id FROM job_offers WHERE /*tenant*/organization_id = $1 AND id = $2";

const GRANT_BOUND_TO: &str = "\
SELECT EXISTS (SELECT 1 FROM link_share_grants
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND id = $4 AND binding_sha256 = $5)";

/// The signed snapshot is the offer's own digest, which the request had to name.
const ACCEPT: &str = "\
UPDATE job_offers
SET status = 'accepted', answered_at = timestamptz 'epoch' + $12 * interval '1 microsecond',
    updated_at = timestamptz 'epoch' + $12 * interval '1 microsecond',
    signature_name = $3, signed_letter_sha256 = letter_sha256, signed_disclosure_pack = $4,
    signed_disclosure_version = $5, signed_disclosure_locale = $6,
    signed_disclosure_sha256 = $7, signature_ip = $8::inet, signature_user_agent = $9,
    answered_email_sha256 = $10, answer_proof = $11
WHERE /*tenant*/organization_id = $1 AND id = $2 AND status = 'sent_to_candidate'";

const DECLINE: &str = "\
UPDATE job_offers
SET status = 'declined', answered_at = timestamptz 'epoch' + $7 * interval '1 microsecond',
    updated_at = timestamptz 'epoch' + $7 * interval '1 microsecond',
    decline_reason = $3, decline_note = $4, answered_email_sha256 = $5, answer_proof = $6
WHERE /*tenant*/organization_id = $1 AND id = $2 AND status = 'sent_to_candidate'";

const APPLICATION_STAGE: &str = "\
SELECT s.category FROM applications a
JOIN pipeline_stages s ON s.organization_id = a.organization_id AND s.id = a.current_stage_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3";

/// Locks an application `FOR UPDATE`: the lock of an accept (§7.7).
pub(super) async fn lock_application_for_update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ApplicationId,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(APPLICATION_FOR_UPDATE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    Ok(())
}

/// The application's current stage and revision, read under its lock.
pub(super) async fn application_position(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ApplicationId,
) -> Result<(Uuid, i64), DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_as(&tenant_sql(APPLICATION_POSITION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// The job's `hired` stage.
pub(super) async fn hired_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Uuid, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(HIRED_STAGE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

/// Adds 1 to the revision of an application that is already in `hired` (§7.15).
pub(super) async fn bump_revision(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: ApplicationId,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(BUMP_REVISION))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// What an answered offer holds besides [`Row`]. Personal data: no `Debug`.
#[derive(Clone, sqlx::FromRow)]
pub(super) struct AnswerRow {
    pub id: Uuid,
    pub status: String,
    pub answered_at: i64,
    pub signature_name: Option<String>,
    pub signed_letter_sha256: Option<Vec<u8>>,
    pub signed_disclosure_sha256: Option<Vec<u8>>,
    pub signed_disclosure_pack: Option<String>,
    pub signed_disclosure_version: Option<i32>,
    pub signed_disclosure_locale: Option<String>,
    pub signature_ip: Option<String>,
    pub signature_user_agent: Option<String>,
    pub decline_reason: Option<String>,
    pub decline_note: Option<String>,
    pub answered_email_sha256: Option<String>,
    pub answer_proof: Option<String>,
    pub link_delivery: Option<String>,
}

/// The answers of those of `offers` that have one.
pub(super) async fn answers(tx: &mut TenantTx, offers: &[Uuid]) -> Result<Vec<AnswerRow>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_as(&tenant_sql(ANSWERS))
        .bind(organization_id.as_uuid())
        .bind(offers)
        .fetch_all(tx.conn())
        .await?)
}

/// The share grant of the offer's current link version.
pub(super) async fn share_grant(tx: &mut TenantTx, offer: Uuid) -> Result<Option<Uuid>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(SHARE_GRANT))
        .bind(organization_id.as_uuid())
        .bind(offer)
        .fetch_one(tx.conn())
        .await?)
}

/// Whether `grant` is a share of `candidate` made under `binding`.
pub(super) async fn grant_bound_to(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    grant: Uuid,
    binding: &str,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(GRANT_BOUND_TO))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(grant)
        .bind(binding)
        .fetch_one(tx.conn())
        .await?)
}

/// The signature evidence of one accept (§7.7).
pub(super) struct Accepted<'a> {
    pub offer: Uuid,
    pub signature_name: &'a str,
    pub disclosure_pack: &'a str,
    pub disclosure_version: i32,
    pub disclosure_locale: &'a str,
    pub disclosure_sha256: &'a [u8],
    pub ip: String,
    pub user_agent: Option<&'a str>,
    pub provenance: &'a str,
    pub proof: &'a str,
    pub at: Timestamp,
}

/// False when the offer is not `sent_to_candidate` any more.
pub(super) async fn accept(tx: &mut TenantTx, answer: Accepted<'_>) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(ACCEPT))
        .bind(organization_id.as_uuid())
        .bind(answer.offer)
        .bind(answer.signature_name)
        .bind(answer.disclosure_pack)
        .bind(answer.disclosure_version)
        .bind(answer.disclosure_locale)
        .bind(answer.disclosure_sha256)
        .bind(answer.ip)
        .bind(answer.user_agent)
        .bind(answer.provenance)
        .bind(answer.proof)
        .bind(micros(answer.at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

pub(super) struct Declined<'a> {
    pub offer: Uuid,
    pub reason: &'a str,
    pub note: Option<&'a str>,
    pub provenance: &'a str,
    pub proof: &'a str,
    pub at: Timestamp,
}

pub(super) async fn decline(tx: &mut TenantTx, answer: Declined<'_>) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(DECLINE))
        .bind(organization_id.as_uuid())
        .bind(answer.offer)
        .bind(answer.reason)
        .bind(answer.note)
        .bind(answer.provenance)
        .bind(answer.proof)
        .bind(micros(answer.at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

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

/// A request belongs to the submission that wrote it: a later one carries a newer
/// `submitted_at` and writes its own rows.
const APPROVAL_AWAITED: &str = "\
SELECT EXISTS (SELECT 1 FROM offer_emails e
    JOIN job_offers o ON o.organization_id = e.organization_id AND o.id = e.offer_id
    JOIN offer_approvals a ON a.organization_id = o.organization_id AND a.offer_id = o.id
        AND a.revision = o.revision
    WHERE /*tenant*/e.organization_id = $1 AND e.id = $2 AND e.created_at >= o.submitted_at
      AND a.approver_user_id = $3 AND a.decision IS NULL)";

/// Whether the offer still waits for this approver's decision on the revision the email asks
/// about.
pub(super) async fn approval_awaited(
    tx: &mut TenantTx,
    email: OfferEmailId,
    approver: UserId,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(APPROVAL_AWAITED))
        .bind(organization_id.as_uuid())
        .bind(email.as_uuid())
        .bind(approver.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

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

/// The emails of offers that go to the candidate.
const DELIVERIES: &str = "\
SELECT offer_id, kind, status, skip_reason,
       (extract(epoch FROM COALESCE(completed_at, created_at)) * 1000000)::bigint AS at
FROM offer_emails
WHERE /*tenant*/organization_id = $1 AND offer_id = ANY($2)
  AND kind NOT IN ('approval_request', 'offer_answered')
ORDER BY created_at, id";

#[derive(sqlx::FromRow)]
pub(super) struct DeliveryRow {
    pub offer_id: Uuid,
    kind: String,
    status: String,
    skip_reason: Option<String>,
    at: i64,
}

impl DeliveryRow {
    pub fn delivery(&self) -> Result<Delivery, DbError> {
        let unknown = || DbError::Query("offer_emails holds an unknown value".into());
        Ok(Delivery {
            kind: EmailKind::parse(&self.kind).ok_or_else(unknown)?,
            status: EmailStatus::parse(&self.status).ok_or_else(unknown)?,
            skip_reason: self
                .skip_reason
                .as_deref()
                .map(|reason| SkipReason::parse(reason).ok_or_else(unknown))
                .transpose()?,
            at: Timestamp::from_microsecond(self.at).map_err(|_| unknown())?,
        })
    }
}

pub(super) async fn deliveries(
    tx: &mut TenantTx,
    offers: &[Uuid],
) -> Result<Vec<DeliveryRow>, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_as(&tenant_sql(DELIVERIES))
        .bind(organization_id.as_uuid())
        .bind(offers)
        .fetch_all(tx.conn())
        .await?)
}
