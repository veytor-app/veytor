//! `jobs` and `job_openings`, read and changed through the caller's own tenant transaction (job
//! requisitions spec §5.1, §5.2; ADR 0005 §1).
//!
//! A job belongs to one business unit. Every function takes that unit, and every query filters on
//! both the transaction's organization and the unit (REL-01): a job of another unit, even of the
//! same organization, is not there.
//!
//! These are the content writes of a draft: no function here writes `jobs.status` or
//! `job_openings.status`, which only the job workflow module changes (ADR 0005 §1). A new job is
//! a `draft` and a new opening is `open`, by the columns' defaults. Every change of a job or its
//! openings locks the job's row first ([`get_for_update`]).

use std::fmt;

use jiff::Timestamp;
use jiff::civil::Date;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::country_packs::{CountryCode, Currency};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, JobOpeningId};
use crate::jobs::drafts::{CurrentOpening, ListCursor};
use crate::jobs::{
    AutopilotMode, JobContent, JobLanguage, JobStatus, KnockoutQuestion, Location, OpeningStatus,
    Requirements, Salary, SalaryPeriod, ScorecardTemplate, WorkplaceType,
};
use crate::repo::candidates::CreatedBy;
use crate::repo::{from_micros, job_gate, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

/// A job of one business unit of the caller's organization.
#[derive(Clone, PartialEq, Eq)]
pub struct Job {
    pub id: JobId,
    pub business_unit_id: BusinessUnitId,
    pub status: JobStatus,
    pub content: JobContent,
    pub created_by: CreatedBy,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub opened_at: Option<Timestamp>,
    pub closed_at: Option<Timestamp>,
    pub filled_at: Option<Timestamp>,
}

impl Job {
    /// Where the next page of a list that ends with this job starts.
    pub fn cursor(&self) -> ListCursor {
        ListCursor {
            created_at: self.created_at,
            id: self.id,
        }
    }
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `JobContent`'s own `Debug` leaves the texts out.
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("business_unit_id", &self.business_unit_id)
            .field("status", &self.status)
            .field("content", &self.content)
            .field("created_by", &self.created_by)
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}

/// One opening of a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opening {
    pub id: JobOpeningId,
    pub job_id: JobId,
    pub status: OpeningStatus,
    pub target_start_date: Option<Date>,
    pub created_at: Timestamp,
    pub filled_at: Option<Timestamp>,
    pub cancelled_at: Option<Timestamp>,
}

impl Opening {
    /// The opening as a replacement of the job's openings sees it.
    pub fn current(&self) -> CurrentOpening {
        CurrentOpening {
            id: self.id,
            status: self.status,
        }
    }
}

/// The columns every `SELECT` of `jobs` reads, in the shape [`read`] expects.
macro_rules! columns {
    () => {
        "id, business_unit_id, status, title, language, contract_type, workplace_type,
       location_country_code, location_subdivision_code, location_city, location_postal_code,
       salary_min_cents, salary_max_cents, currency, salary_period, description,
       requirements_json::text AS requirements_json,
       knockout_questions::text AS knockout_questions,
       scorecard_template::text AS scorecard_template,
       autopilot_mode, department, created_by::text AS created_by,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at,
       (extract(epoch FROM opened_at) * 1000000)::bigint AS opened_at,
       (extract(epoch FROM closed_at) * 1000000)::bigint AS closed_at,
       (extract(epoch FROM filled_at) * 1000000)::bigint AS filled_at,
       (extract(epoch FROM valid_through) * 1000000)::bigint AS valid_through"
    };
}

const GET: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3"
);

const GET_MANY: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)"
);

/// [`GET`], locking the row: every change to a job or its openings locks it first (ADR 0005 §1,
/// lock order).
const GET_FOR_UPDATE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR UPDATE"
);

const GET_FOR_NO_KEY_UPDATE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR NO KEY UPDATE"
);

const GET_FOR_SHARE: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR SHARE"
);

const LIST: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
  AND ($3::text IS NULL OR status = $3)
  AND ($4::bigint IS NULL OR (created_at, id) < (to_timestamp($4::float8 / 1000000), $5::uuid))
ORDER BY created_at DESC, id DESC
LIMIT $6"
);

const LIST_OPEN: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM jobs
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND status = 'open'
  AND ($3::bigint IS NULL
       OR opened_at < to_timestamp($3::float8 / 1000000)
       OR (opened_at = to_timestamp($3::float8 / 1000000) AND id > $4::uuid))
ORDER BY opened_at DESC, id
LIMIT $5"
);

// These defaults match the backfill in the pipeline contract migration (ADR 0008 §5).
const INSERT: &str = "\
WITH created_job AS (
INSERT INTO jobs (
    id, organization_id, business_unit_id, title, language, contract_type, workplace_type,
    location_country_code, location_subdivision_code, location_city, salary_min_cents,
    salary_max_cents, currency, salary_period, description, requirements_json,
    knockout_questions, scorecard_template, autopilot_mode, created_by, created_at, updated_at,
    department, location_postal_code, valid_through
) VALUES ($3, $1, $2, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16::jsonb,
    $17::jsonb, $18::jsonb, $19, $22::jsonb, to_timestamp($23::float8 / 1000000),
    to_timestamp($23::float8 / 1000000), $20, $21, to_timestamp($24::float8 / 1000000))
RETURNING id, organization_id, business_unit_id, created_at
)
INSERT INTO pipeline_stages (
    id, organization_id, business_unit_id, job_id, category, default_key, position,
    created_at, updated_at
)
SELECT gen_random_uuid(), job.organization_id, job.business_unit_id, job.id,
       defaults.category, defaults.default_key, defaults.position, job.created_at, job.created_at
FROM created_job AS job
CROSS JOIN (VALUES
    ('active', 'applied', 'C'),
    ('active', 'screening', 'O'),
    ('active', 'interview', 'b'),
    ('active', 'offer', 'n'),
    ('hired', 'hired', 'x'),
    ('rejected', 'rejected', 'y')
) AS defaults (category, default_key, position)";

/// Replaces the content of a draft. The status condition is a backstop: the caller checked the
/// status under the row lock.
const UPDATE_CONTENT: &str = "\
UPDATE jobs
SET title = $4, language = $5, contract_type = $6, workplace_type = $7,
    location_country_code = $8, location_subdivision_code = $9, location_city = $10,
    salary_min_cents = $11, salary_max_cents = $12, currency = $13, salary_period = $14,
    description = $15, requirements_json = $16::jsonb, knockout_questions = $17::jsonb,
    scorecard_template = $18::jsonb, autopilot_mode = $19,
    updated_at = to_timestamp($22::float8 / 1000000), department = $20,
    location_postal_code = $21, valid_through = to_timestamp($23::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND status = 'draft'";

/// The one content change of an open job (career builder spec §5.2).
const SET_VALID_THROUGH: &str = "\
UPDATE jobs
SET valid_through = to_timestamp($4::float8 / 1000000),
    updated_at = to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND status = 'open'";

/// Marks a draft as changed after its openings changed.
const TOUCH: &str = "\
UPDATE jobs
SET updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND status = 'draft'";

const OPENINGS: &str = "\
SELECT id, job_id, status, to_char(target_start_date, 'YYYY-MM-DD') AS target_start_date,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM filled_at) * 1000000)::bigint AS filled_at,
       (extract(epoch FROM cancelled_at) * 1000000)::bigint AS cancelled_at
FROM job_openings
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = ANY($3)
ORDER BY job_id, created_at, id";

const INSERT_OPENING: &str = "\
INSERT INTO job_openings (id, organization_id, business_unit_id, job_id, target_start_date,
    created_at)
VALUES ($4, $1, $2, $3, $5::date, to_timestamp($6::float8 / 1000000))";

const SET_OPENING_DATE: &str = "\
UPDATE job_openings
SET target_start_date = $5::date
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id = $4";

/// Removes openings of a job; a filled opening is never removed.
const DELETE_OPENINGS: &str = "\
DELETE FROM job_openings
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND id = ANY($4) AND status <> 'filled'";

/// The queries of this module. The REL-01 test runs each of them through this module's
/// functions and proves they filter on both the organization and the unit.
pub const UNIT_QUERIES: [&str; 12] = [
    GET_MANY,
    GET,
    GET_FOR_UPDATE,
    LIST,
    INSERT,
    UPDATE_CONTENT,
    SET_VALID_THROUGH,
    TOUCH,
    OPENINGS,
    INSERT_OPENING,
    SET_OPENING_DATE,
    DELETE_OPENINGS,
];

/// A stored value outside what this build understands: the schema and the code disagree.
#[derive(Debug, thiserror::Error)]
#[error("{0} holds a value this build does not know")]
struct UnknownValue(&'static str);

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
}

fn json<T: serde::de::DeserializeOwned>(row: &PgRow, column: &'static str) -> Result<T, DbError> {
    let text: String = row.try_get(column)?;
    serde_json::from_str(&text).map_err(|_| unknown(column))
}

fn read(row: PgRow) -> Result<Job, DbError> {
    let text = |column: &'static str| -> Result<String, DbError> { Ok(row.try_get(column)?) };
    let min: Option<i64> = row.try_get("salary_min_cents")?;
    let max: Option<i64> = row.try_get("salary_max_cents")?;
    let period: Option<String> = row.try_get("salary_period")?;
    let salary = match (min, max, period) {
        (Some(min), Some(max), Some(period)) => Some(Salary {
            min_minor_units: min,
            max_minor_units: max,
            period: SalaryPeriod::parse(&period).ok_or_else(|| unknown("jobs.salary_period"))?,
        }),
        (None, None, None) => None,
        _ => return Err(unknown("jobs.salary_min_cents")),
    };
    let optional_time = |value: Option<i64>| value.map(from_micros);
    Ok(Job {
        id: JobId::from_uuid(row.try_get("id")?),
        business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
        status: JobStatus::parse(&text("status")?).ok_or_else(|| unknown("jobs.status"))?,
        content: JobContent {
            title: text("title")?,
            language: JobLanguage::parse(&text("language")?)
                .ok_or_else(|| unknown("jobs.language"))?,
            contract_type: row.try_get("contract_type")?,
            workplace_type: WorkplaceType::parse(&text("workplace_type")?)
                .ok_or_else(|| unknown("jobs.workplace_type"))?,
            location: Location {
                country: CountryCode::parse(&text("location_country_code")?)
                    .ok_or_else(|| unknown("jobs.location_country_code"))?,
                subdivision: row.try_get("location_subdivision_code")?,
                city: row.try_get("location_city")?,
                postal_code: row.try_get("location_postal_code")?,
            },
            currency: Currency::parse(&text("currency")?)
                .ok_or_else(|| unknown("jobs.currency"))?,
            salary,
            description: text("description")?,
            department: row.try_get("department")?,
            requirements: json::<Requirements>(&row, "requirements_json")?,
            knockout_questions: json::<Vec<KnockoutQuestion>>(&row, "knockout_questions")?,
            scorecard_template: json::<ScorecardTemplate>(&row, "scorecard_template")?,
            autopilot_mode: AutopilotMode::parse(&text("autopilot_mode")?)
                .ok_or_else(|| unknown("jobs.autopilot_mode"))?,
            valid_through: optional_time(row.try_get("valid_through")?),
        },
        created_by: CreatedBy::staff_from_json(&text("created_by")?)
            .ok_or_else(|| unknown("jobs.created_by"))?,
        created_at: from_micros(row.try_get("created_at")?),
        updated_at: from_micros(row.try_get("updated_at")?),
        opened_at: optional_time(row.try_get("opened_at")?),
        closed_at: optional_time(row.try_get("closed_at")?),
        filled_at: optional_time(row.try_get("filled_at")?),
    })
}

pub(crate) fn read_opening(row: PgRow) -> Result<Opening, DbError> {
    let status: String = row.try_get("status")?;
    let date: Option<String> = row.try_get("target_start_date")?;
    let filled_at: Option<i64> = row.try_get("filled_at")?;
    let cancelled_at: Option<i64> = row.try_get("cancelled_at")?;
    Ok(Opening {
        id: JobOpeningId::from_uuid(row.try_get("id")?),
        job_id: JobId::from_uuid(row.try_get("job_id")?),
        status: OpeningStatus::parse(&status).ok_or_else(|| unknown("job_openings.status"))?,
        target_start_date: date
            .map(|date| {
                date.parse()
                    .map_err(|_| unknown("job_openings.target_start_date"))
            })
            .transpose()?,
        created_at: from_micros(row.try_get("created_at")?),
        filled_at: filled_at.map(from_micros),
        cancelled_at: cancelled_at.map(from_micros),
    })
}

/// One job of `unit`, or `None` (also for a job of another unit or organization).
pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<Option<Job>, DbError> {
    fetch_one(tx, GET, unit, id).await
}

/// The jobs of `ids` that are of the unit, in one statement, in no order.
pub async fn get_many(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    ids: &[Uuid],
) -> Result<Vec<Job>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(GET_MANY))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// [`get`], locking the job's row until the transaction ends, behind the job gate (ADR 0005
/// §1).
pub async fn get_for_update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<Option<Job>, DbError> {
    job_gate::lock(tx.conn(), id).await?;
    fetch_one(tx, GET_FOR_UPDATE, unit, id).await
}

/// [`get_for_update`] for a write that changes no key of the job: it does not wait for the
/// foreign-key locks of the rows that reference the job.
pub async fn get_for_no_key_update(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<Option<Job>, DbError> {
    job_gate::lock(tx.conn(), id).await?;
    fetch_one(tx, GET_FOR_NO_KEY_UPDATE, unit, id).await
}

/// [`get_for_share`] for a background scoring or import commit, which waits behind a waiting
/// writer at the job gate (ADR 0005 §1). Such a transaction never asks for the gate exclusive.
pub(crate) async fn get_for_scoring(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<Option<Job>, DbError> {
    job_gate::share(tx.conn(), id).await?;
    fetch_one(tx, GET_FOR_SHARE, unit, id).await
}

/// Reads the row under a shared lock until the transaction ends.
pub async fn get_for_share(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<Option<Job>, DbError> {
    fetch_one(tx, GET_FOR_SHARE, unit, id).await
}

async fn fetch_one(
    tx: &mut TenantTx,
    query: &'static str,
    unit: BusinessUnitId,
    id: JobId,
) -> Result<Option<Job>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(read).transpose()
}

/// Up to `limit` jobs of `unit`, newest first, starting after `after`, only those in `status`
/// when it is given.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    status: Option<JobStatus>,
    after: Option<ListCursor>,
    limit: u32,
) -> Result<Vec<Job>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(status.map(JobStatus::as_str))
        .bind(after.map(|cursor| micros(cursor.created_at)))
        .bind(after.map(|cursor| cursor.id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// Up to `limit` open jobs of `unit`, latest opened first and then by ID, starting after the
/// `(opened_at, id)` position `after`.
pub async fn list_open(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    after: Option<(Timestamp, JobId)>,
    limit: u32,
) -> Result<Vec<Job>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST_OPEN))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(after.map(|(opened_at, _)| micros(opened_at)))
        .bind(after.map(|(_, id)| id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// The openings of `jobs` (each of `unit`), by job and then in creation order.
pub async fn openings(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    jobs: &[JobId],
) -> Result<Vec<Opening>, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = jobs.iter().map(|id| id.as_uuid()).collect();
    let rows = sqlx::query(&tenant_sql(OPENINGS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read_opening).collect()
}

/// The values every write of a job's content binds, as `$4` to `$21`.
fn bind_content<'q>(
    query: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    content: &'q JobContent,
) -> Result<sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>, DbError> {
    let to_json = |value: Result<String, serde_json::Error>| {
        value.map_err(|err| DbError::Query(Box::new(err)))
    };
    Ok(query
        .bind(&content.title)
        .bind(content.language.as_str())
        .bind(content.contract_type.as_deref())
        .bind(content.workplace_type.as_str())
        .bind(content.location.country.as_str())
        .bind(content.location.subdivision.as_deref())
        .bind(content.location.city.as_deref())
        .bind(content.salary.map(|s| s.min_minor_units))
        .bind(content.salary.map(|s| s.max_minor_units))
        .bind(content.currency.as_str())
        .bind(content.salary.map(|s| s.period.as_str()))
        .bind(&content.description)
        .bind(to_json(serde_json::to_string(&content.requirements))?)
        .bind(to_json(serde_json::to_string(&content.knockout_questions))?)
        .bind(to_json(serde_json::to_string(&content.scorecard_template))?)
        .bind(content.autopilot_mode.as_str())
        .bind(content.department.as_deref())
        .bind(content.location.postal_code.as_deref()))
}

/// Creates a draft job of `unit` with its default pipeline at `now`.
pub async fn create(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
    content: &JobContent,
    created_by: CreatedBy,
    now: Timestamp,
) -> Result<Job, DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT);
    let query = sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid());
    bind_content(query, content)?
        .bind(created_by.to_json())
        .bind(micros(now))
        .bind(content.valid_through.map(micros))
        .execute(tx.conn())
        .await?;
    Ok(get(tx, unit, id).await?.expect("the job was just created"))
}

/// Replaces the content of a draft job of `unit`, at `now`. `None` when there is no such draft.
pub async fn update_content(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
    content: &JobContent,
    now: Timestamp,
) -> Result<Option<Job>, DbError> {
    let organization_id = tx.organization_id();
    let sql = tenant_sql(UPDATE_CONTENT);
    let query = sqlx::query(&sql)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid());
    let result = bind_content(query, content)?
        .bind(micros(now))
        .bind(content.valid_through.map(micros))
        .execute(tx.conn())
        .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }
    get(tx, unit, id).await
}

/// Sets or clears `valid_through` of an open job of `unit`, at `now`. `None` when there is no
/// such open job.
pub async fn set_valid_through(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
    valid_through: Option<Timestamp>,
    now: Timestamp,
) -> Result<Option<Job>, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(SET_VALID_THROUGH))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(valid_through.map(micros))
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    if result.rows_affected() == 0 {
        return Ok(None);
    }
    get(tx, unit, id).await
}

/// Sets `updated_at` of a draft job of `unit` to `now`. Whether there was such a draft.
pub async fn touch(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: JobId,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(TOUCH))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Adds an `open` opening to job `job` of `unit`, created at `now`.
pub async fn add_opening(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    id: JobOpeningId,
    target_start_date: Option<Date>,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT_OPENING);
    sqlx::query(INSERT_OPENING)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(id.as_uuid())
        .bind(target_start_date.map(|date| date.to_string()))
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Sets the target start date of opening `id` of job `job` of `unit`. Whether it exists.
pub async fn set_opening_date(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    id: JobOpeningId,
    target_start_date: Option<Date>,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let result = sqlx::query(&tenant_sql(SET_OPENING_DATE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(id.as_uuid())
        .bind(target_start_date.map(|date| date.to_string()))
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected() == 1)
}

/// Removes the openings `ids` of job `job` of `unit`, except filled ones. Returns how many.
pub async fn remove_openings(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    ids: &[JobOpeningId],
) -> Result<u64, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = ids.iter().map(|id| id.as_uuid()).collect();
    let result = sqlx::query(&tenant_sql(DELETE_OPENINGS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(ids)
        .execute(tx.conn())
        .await?;
    Ok(result.rows_affected())
}
