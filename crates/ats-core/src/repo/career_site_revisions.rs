//! `career_site_revisions` (spec §5.1). Every query filters on the transaction's organization and
//! on the business unit (REL-01). Content is written once; only [`archive`] and [`publish`]
//! change a row, and the caller holds the unit's lock
//! ([`crate::repo::business_units::get_for_update`]) across them.

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, CareerSiteRevisionId, UserId};
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

const INSERT: &str = "\
INSERT INTO career_site_revisions (
    id, organization_id, business_unit_id, status, parent_revision_id, language,
    career_site_schema_json, prompt_history_json, created_by, created_at
) VALUES ($3, $1, $2, 'draft', $4, $5, $6::jsonb, $7::jsonb, $8,
          to_timestamp($9::float8 / 1000000))";

const GET: &str = "\
SELECT id, status, parent_revision_id, language,
       career_site_schema_json::text AS document, prompt_history_json::text AS prompt_history,
       created_by,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM published_at) * 1000000)::bigint AS published_at
FROM career_site_revisions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const PUBLISHED_ID: &str = "\
SELECT id FROM career_site_revisions
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND status = 'published'";

const ARCHIVE: &str = "\
UPDATE career_site_revisions SET status = 'archived'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND status = 'published'";

const PUBLISH: &str = "\
UPDATE career_site_revisions
SET status = 'published', published_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

/// The queries of this module, all addressed by unit, for the REL-01 test.
pub const UNIT_QUERIES: [&str; 5] = [INSERT, GET, PUBLISHED_ID, ARCHIVE, PUBLISH];

/// A new draft. `document` and `prompt_history` are already validated and serialized.
pub struct NewRevision<'a> {
    pub id: CareerSiteRevisionId,
    pub parent_revision_id: Option<CareerSiteRevisionId>,
    pub language: &'a str,
    pub document: &'a str,
    pub prompt_history: &'a str,
    pub created_by: UserId,
    pub created_at: Timestamp,
}

/// A stored revision, its JSON columns as text.
pub struct StoredRevision {
    pub id: CareerSiteRevisionId,
    pub status: String,
    pub parent_revision_id: Option<CareerSiteRevisionId>,
    pub language: String,
    pub document: String,
    pub prompt_history: String,
    pub created_by: UserId,
    pub created_at: Timestamp,
    pub published_at: Option<Timestamp>,
}

pub async fn insert(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: &NewRevision<'_>,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(new.id.as_uuid())
        .bind(new.parent_revision_id.map(CareerSiteRevisionId::as_uuid))
        .bind(new.language)
        .bind(new.document)
        .bind(new.prompt_history)
        .bind(new.created_by.as_uuid())
        .bind(micros(new.created_at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CareerSiteRevisionId,
) -> Result<Option<StoredRevision>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(read).transpose()
}

pub async fn published_id(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
) -> Result<Option<CareerSiteRevisionId>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(PUBLISHED_ID))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| Ok(CareerSiteRevisionId::from_uuid(row.try_get("id")?)))
        .transpose()
}

/// Archives the published revision `id`. Call it before [`publish`]: a unit has at most one
/// published row.
pub async fn archive(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CareerSiteRevisionId,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(ARCHIVE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Publishes `id`. Returns whether the unit has that revision.
pub async fn publish(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CareerSiteRevisionId,
    at: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(PUBLISH))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() == 1)
}

fn read(row: PgRow) -> Result<StoredRevision, DbError> {
    let parent: Option<uuid::Uuid> = row.try_get("parent_revision_id")?;
    let published: Option<i64> = row.try_get("published_at")?;
    Ok(StoredRevision {
        id: CareerSiteRevisionId::from_uuid(row.try_get("id")?),
        status: row.try_get("status")?,
        parent_revision_id: parent.map(CareerSiteRevisionId::from_uuid),
        language: row.try_get("language")?,
        document: row.try_get("document")?,
        prompt_history: row.try_get("prompt_history")?,
        created_by: UserId::from_uuid(row.try_get("created_by")?),
        created_at: from_micros(row.try_get("created_at")?),
        published_at: published.map(from_micros),
    })
}
