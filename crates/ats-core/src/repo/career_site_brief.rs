//! What a unit's open jobs tell the career site generator (career builder v2 spec §7.1): distinct
//! departments, workplace types and cities. No title, text, salary or candidate data is read.

use sqlx::Row;

use crate::career_site::generate::{MAX_BRIEF_VALUES, OpenJobs};
use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

const OPEN_JOBS: &str = "\
SELECT ARRAY(SELECT DISTINCT department FROM jobs
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND status = 'open'
               AND department IS NOT NULL ORDER BY 1 LIMIT $3) AS departments,
       ARRAY(SELECT DISTINCT workplace_type FROM jobs
             WHERE organization_id = $1 AND business_unit_id = $2 AND status = 'open'
             ORDER BY 1) AS workplace_types,
       ARRAY(SELECT DISTINCT location_city FROM jobs
             WHERE organization_id = $1 AND business_unit_id = $2 AND status = 'open'
               AND location_city IS NOT NULL ORDER BY 1 LIMIT $3) AS cities";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 1] = [OPEN_JOBS];

/// The summary of the open jobs of `unit`.
pub async fn open_jobs(tx: &mut TenantTx, unit: BusinessUnitId) -> Result<OpenJobs, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(OPEN_JOBS))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(i64::from(MAX_BRIEF_VALUES))
        .fetch_one(tx.conn())
        .await?;
    Ok(OpenJobs {
        departments: row.try_get("departments")?,
        workplace_types: row.try_get("workplace_types")?,
        cities: row.try_get("cities")?,
    })
}
